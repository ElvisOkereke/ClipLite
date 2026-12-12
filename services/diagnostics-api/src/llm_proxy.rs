//! The metered model proxy: `POST /api/agent/llm/v1/messages` (metered) and
//! `/api/agent/llm/v1/messages/count_tokens` (forwarded, not metered). Every other path under
//! `/api/agent/llm` is 404, with no normalisation. The caller authenticates with its run
//! token (`Authorization: Bearer` or `x-api-key`); the gateway key never leaves the server.
//!
//! Metering follows the runner-side proxy it replaces (`tools/agent/proxy.mjs`):
//! - Before forwarding, a request reserves its worst case,
//!   `(body_bytes / 4) * input_price + max_tokens * output_price` (max_tokens defaults to
//!   32000), priced by the request's model. A request whose model has no price is refused,
//!   so nothing is ever priced below what it costs.
//! - It is refused (429, the Task 6 body) when the run's spend plus its in-flight reservations
//!   plus this one would pass the run's cap, or when this month's spend plus every in-flight
//!   reservation plus this one would pass the monthly cap.
//! - Usage is read from the response only: the JSON `usage`, or the SSE `message_start` and
//!   `message_delta` events (incrementally, never from content text). The response's model
//!   is preferred for pricing, then the request's; an unknown model is priced as opus.
//! - A call settles exactly once. A complete response costs its usage; a complete 2xx
//!   without usage costs the reservation; a complete non-2xx without usage is free. Any
//!   incomplete call (client gone, upstream reset, timeout) costs max(usage, reservation),
//!   because the gateway may already have billed it. Only a failure to connect is free.
//! - Spend is added to the run's row after every call. In-flight reservations live in
//!   memory (one Cloud Run instance) behind one lock that also covers the admission check
//!   and the spend write, so concurrent calls cannot both squeeze under a cap.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::Value;
use sqlx::PgPool;

use crate::auth::ClientIp;
use crate::error::AppError;
use crate::routes::agent::{authenticate_run, run_token};
use crate::AppState;

/// Largest accepted request body.
pub const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
/// `max_tokens` assumed when a request does not give a usable one.
pub const DEFAULT_MAX_TOKENS: f64 = 32000.0;
/// Prices of models nobody recognises (the most expensive one).
pub const FALLBACK_MODEL: &str = "claude-opus-5-5";
/// The gateway's Cloudflare rejects clients whose user agent does not start `claude-cli/`.
pub const UPSTREAM_USER_AGENT: &str = "claude-cli/agent-proxy";
/// Longest model call (Cloud Run's request timeout for streaming).
pub const LLM_TIMEOUT: Duration = Duration::from_secs(900);
/// The models every price table must have.
pub const REQUIRED_MODELS: [&str; 3] = ["claude-sonnet-5-5", "claude-opus-5-5", "claude-haiku-5-5"];

/// JSON responses larger than this are passed through but not parsed for usage (a 2xx is
/// then charged its reservation).
const MAX_JSON_USAGE_BYTES: usize = 8 * 1024 * 1024;
/// SSE lines longer than this are skipped (usage events are small).
const MAX_SSE_LINE: usize = 1024 * 1024;

pub const BUDGET_BODY: &str =
    r#"{"type":"error","error":{"type":"rate_limit_error","message":"agent run budget reached"}}"#;
pub const NOT_FOUND_BODY: &str = r#"{"type":"error","error":{"type":"not_found_error","message":"not found"}}"#;
pub const TOO_LARGE_BODY: &str =
    r#"{"type":"error","error":{"type":"request_too_large","message":"request body too large"}}"#;
pub const AUTH_BODY: &str = r#"{"type":"error","error":{"type":"authentication_error","message":"invalid run token"}}"#;
pub const BAD_GATEWAY_BODY: &str =
    r#"{"type":"error","error":{"type":"api_error","message":"upstream connection failed"}}"#;
pub const BAD_MODEL_BODY: &str =
    r#"{"type":"error","error":{"type":"invalid_request_error","message":"model is missing or has no price"}}"#;
pub const INTERNAL_BODY: &str = r#"{"type":"error","error":{"type":"api_error","message":"internal error"}}"#;

// ---------------------------------------------------------------------------------------
// Prices

/// USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelPrice {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

pub type Prices = BTreeMap<String, ModelPrice>;

/// The Global Constraints table (same values as `tools/agent/prices.json`).
pub fn default_prices() -> Prices {
    let p = |input, output, cache_read, cache_write| ModelPrice { input, output, cache_read, cache_write };
    BTreeMap::from([
        ("claude-sonnet-5-5".to_string(), p(2.0, 10.0, 0.10, 2.50)),
        ("claude-opus-5-5".to_string(), p(4.0, 20.0, 0.20, 5.00)),
        ("claude-haiku-5-5".to_string(), p(0.10, 0.50, 0.01, 0.125)),
    ])
}

/// A price table from JSON (`AGENT_PRICES_JSON`), validated like the runner proxy did.
pub fn parse_prices(json: &str) -> Result<Prices, String> {
    let prices: Prices = serde_json::from_str(json).map_err(|e| format!("not a price table: {e}"))?;
    validate_prices(&prices)?;
    Ok(prices)
}

pub fn validate_prices(prices: &Prices) -> Result<(), String> {
    for m in REQUIRED_MODELS {
        if !prices.contains_key(m) {
            return Err(format!("missing entry for {m}"));
        }
    }
    for (m, p) in prices {
        for (f, v) in
            [("input", p.input), ("output", p.output), ("cache_read", p.cache_read), ("cache_write", p.cache_write)]
        {
            if !v.is_finite() || v < 0.0 {
                return Err(format!("{m}.{f} must be a non-negative number"));
            }
        }
    }
    Ok(())
}

/// The price entry for a model id: exact, then without an `@suffix` and a trailing
/// `-YYYYMMDD`, then the longest entry that prefixes it.
pub fn resolve_model<'a>(id: &str, prices: &'a Prices) -> Option<&'a str> {
    if id.is_empty() {
        return None;
    }
    if let Some((k, _)) = prices.get_key_value(id) {
        return Some(k);
    }
    let mut stripped = id.split('@').next().unwrap_or_default();
    if let Some((head, tail)) = stripped.rsplit_once('-') {
        if tail.len() == 8 && tail.bytes().all(|b| b.is_ascii_digit()) {
            stripped = head;
        }
    }
    if let Some((k, _)) = prices.get_key_value(stripped) {
        return Some(k);
    }
    prices.keys().filter(|k| stripped.starts_with(k.as_str())).max_by_key(|k| k.len()).map(String::as_str)
}

fn price_of<'a>(model: Option<&str>, prices: &'a Prices) -> &'a ModelPrice {
    let key = model.and_then(|m| resolve_model(m, prices)).unwrap_or(FALLBACK_MODEL);
    prices.get(key).or_else(|| prices.get(FALLBACK_MODEL)).expect("validated price table has the fallback model")
}

// ---------------------------------------------------------------------------------------
// Usage

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
}

/// Usage fields that were present (a `message_delta` overrides only what it carries).
#[derive(Debug, Clone, Copy, Default)]
struct PartialUsage([Option<u64>; 4]);

const USAGE_KEYS: [&str; 4] =
    ["input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"];

impl PartialUsage {
    fn pick(v: Option<&Value>) -> Self {
        let mut out = [None; 4];
        if let Some(o) = v.and_then(Value::as_object) {
            for (i, k) in USAGE_KEYS.iter().enumerate() {
                out[i] = o.get(*k).and_then(Value::as_f64).filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 1e15) as u64);
            }
        }
        PartialUsage(out)
    }

    fn merge(start: &Self, delta: &Self) -> Usage {
        let f = |i: usize| delta.0[i].or(start.0[i]).unwrap_or(0);
        Usage {
            input_tokens: f(0),
            output_tokens: f(1),
            cache_read_input_tokens: f(2),
            cache_creation_input_tokens: f(3),
        }
    }
}

/// Cost of `usage` at `model`'s price (an unknown model costs as opus).
pub fn cost_of(usage: &Usage, model: Option<&str>, prices: &Prices) -> f64 {
    let p = price_of(model, prices);
    (usage.input_tokens as f64 * p.input
        + usage.output_tokens as f64 * p.output
        + usage.cache_read_input_tokens as f64 * p.cache_read
        + usage.cache_creation_input_tokens as f64 * p.cache_write)
        / 1e6
}

/// The worst case of a request: its body as input tokens (4 bytes each) plus `max_tokens`
/// of output.
pub fn reservation(body_len: usize, max_tokens: f64, price: &ModelPrice) -> f64 {
    ((body_len as f64 / 4.0) * price.input + max_tokens * price.output) / 1e6
}

/// The request's `model` and `max_tokens` (32000 unless a positive number).
pub fn request_params(body: &[u8]) -> (Option<String>, f64) {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return (None, DEFAULT_MAX_TOKENS);
    };
    let model = v.get("model").and_then(Value::as_str).map(str::to_string);
    let max = v.get("max_tokens").and_then(Value::as_f64).filter(|n| n.is_finite() && *n > 0.0);
    (model, max.unwrap_or(DEFAULT_MAX_TOKENS))
}

/// Incremental SSE usage reader: keeps the current line and the usage, never the stream.
/// Lines may be split across chunks and end in `\n` or `\r\n`.
#[derive(Default)]
pub struct SseUsageParser {
    line: Vec<u8>,
    skipping: bool,
    start: PartialUsage,
    delta: PartialUsage,
    model: Option<String>,
    seen: bool,
}

impl SseUsageParser {
    pub fn push(&mut self, mut chunk: &[u8]) {
        while !chunk.is_empty() {
            match chunk.iter().position(|b| *b == b'\n') {
                Some(i) => {
                    self.append(&chunk[..i]);
                    self.end_line();
                    chunk = &chunk[i + 1..];
                }
                None => {
                    self.append(chunk);
                    chunk = &[];
                }
            }
        }
    }

    fn append(&mut self, part: &[u8]) {
        if self.skipping {
            return;
        }
        if self.line.len() + part.len() > MAX_SSE_LINE {
            self.skipping = true;
            self.line.clear();
            return;
        }
        self.line.extend_from_slice(part);
    }

    fn end_line(&mut self) {
        let line = std::mem::take(&mut self.line);
        if !std::mem::take(&mut self.skipping) {
            self.line_done(&line);
        }
    }

    fn line_done(&mut self, raw: &[u8]) {
        let line = raw.strip_suffix(b"\r").unwrap_or(raw);
        let Some(data) = line.strip_prefix(b"data:") else { return };
        if !data.windows(5).any(|w| w == b"usage") {
            return;
        }
        let Ok(ev) = serde_json::from_slice::<Value>(data.trim_ascii()) else { return };
        match ev.get("type").and_then(Value::as_str) {
            Some("message_start") => {
                if let Some(m) = ev.get("message").filter(|m| m.is_object()) {
                    self.start = PartialUsage::pick(m.get("usage"));
                    if let Some(id) = m.get("model").and_then(Value::as_str) {
                        self.model = Some(id.to_string());
                    }
                    self.seen = true;
                }
            }
            Some("message_delta") => {
                if let Some(u) = ev.get("usage").filter(|u| u.is_object()) {
                    self.delta = PartialUsage::pick(Some(u)); // the last delta wins
                    self.seen = true;
                }
            }
            _ => {}
        }
    }

    /// The usage so far (and the response's model), or `None` if no usage event was seen.
    pub fn result(&mut self) -> Option<(Usage, Option<String>)> {
        if !self.line.is_empty() && !self.skipping {
            let line = std::mem::take(&mut self.line);
            self.line_done(&line);
        }
        self.seen.then(|| (PartialUsage::merge(&self.start, &self.delta), self.model.clone()))
    }
}

/// Usage of a whole SSE text.
pub fn usage_from_sse(text: &[u8]) -> Option<Usage> {
    let mut p = SseUsageParser::default();
    p.push(text);
    p.result().map(|(u, _)| u)
}

/// The top-level `usage` (and `model`) of a JSON response.
pub fn usage_from_json(body: &[u8]) -> Option<(Usage, Option<String>)> {
    let v: Value = serde_json::from_slice(body).ok()?;
    let usage = v.get("usage").filter(|u| u.is_object())?;
    let model = v.get("model").and_then(Value::as_str).map(str::to_string);
    Some((PartialUsage::merge(&PartialUsage::default(), &PartialUsage::pick(Some(usage))), model))
}

// ---------------------------------------------------------------------------------------
// The proxy and its meter

/// The gateway: where calls go and the key they carry.
pub struct LlmProxy {
    base: String,
    auth: HeaderValue,
    client: reqwest::Client,
    prices: Prices,
}

impl std::fmt::Debug for LlmProxy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LlmProxy").field("base", &self.base).field("key", &"<redacted>").finish()
    }
}

impl LlmProxy {
    /// Fails (without echoing it) if the key cannot be sent as a header.
    pub fn new(key: String, base_url: url::Url, prices: Prices) -> anyhow::Result<Self> {
        validate_prices(&prices).map_err(|e| anyhow::anyhow!("prices: {e}"))?;
        let mut auth = HeaderValue::from_str(&format!("Bearer {key}"))
            .map_err(|_| anyhow::anyhow!("the gateway key contains characters a header cannot carry"))?;
        auth.set_sensitive(true);
        let client = reqwest::Client::builder()
            .no_proxy()
            // A redirect could carry the key elsewhere.
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(15))
            .timeout(LLM_TIMEOUT)
            .build()?;
        Ok(LlmProxy { base: base_url.as_str().trim_end_matches('/').to_string(), auth, client, prices })
    }

    pub fn prices(&self) -> &Prices {
        &self.prices
    }
}

#[derive(Default)]
struct MeterState {
    /// In-flight reservations per run.
    reserved: HashMap<i64, f64>,
    /// Charges whose database write failed, still counted against the caps.
    unpersisted: HashMap<i64, f64>,
    in_flight: usize,
}

/// In-flight reservations, shared by every request of this instance.
#[derive(Default)]
pub struct Meter {
    state: tokio::sync::Mutex<MeterState>,
}

enum Admission {
    Admitted,
    OverBudget,
    /// The run finished or its token expired since authentication.
    Closed,
}

impl Meter {
    /// Metered calls not yet settled (settlement finishes on a spawned task).
    pub async fn in_flight(&self) -> usize {
        self.state.lock().await.in_flight
    }

    /// Checks both caps and, if the call fits, reserves `reservation` for it (a metered call
    /// is then in flight until settled). Holds the lock across the read, so admissions are
    /// serialised with each other and with settlements.
    async fn admit(
        &self,
        db: &PgPool,
        run_id: i64,
        reservation: f64,
        monthly_cap: f64,
        metered: bool,
    ) -> Result<Admission, sqlx::Error> {
        let mut st = self.state.lock().await;
        let row: Option<(f64, Option<f64>, bool, f64)> = sqlx::query_as(
            "SELECT COALESCE(r.est_usd, 0)::float8, r.cap_usd::float8,
                    r.finished_at IS NULL AND r.token_expires_at > now(),
                    (SELECT COALESCE(SUM(est_usd), 0)::float8 FROM agent_runs
                     WHERE started_at >= date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')
             FROM agent_runs r WHERE r.id = $1",
        )
        .bind(run_id)
        .fetch_optional(db)
        .await?;
        let Some((run_spent, cap, live, month_spent)) = row else { return Ok(Admission::Closed) };
        if !live {
            return Ok(Admission::Closed);
        }
        let Some(cap) = cap else { return Ok(Admission::OverBudget) };
        let run_spent = run_spent + st.unpersisted.get(&run_id).copied().unwrap_or(0.0);
        let run_reserved = st.reserved.get(&run_id).copied().unwrap_or(0.0);
        let month = month_spent + st.unpersisted.values().sum::<f64>();
        let all_reserved: f64 = st.reserved.values().sum();
        if run_spent >= cap
            || run_spent + run_reserved + reservation > cap
            || month >= monthly_cap
            || month + all_reserved + reservation > monthly_cap
        {
            return Ok(Admission::OverBudget);
        }
        if metered {
            *st.reserved.entry(run_id).or_default() += reservation;
            st.in_flight += 1;
        }
        Ok(Admission::Admitted)
    }

    /// Writes a charge (if any) and then releases the reservation, under the lock.
    async fn persist(&self, db: PgPool, run_id: i64, reservation: f64, charge: Option<(f64, Usage)>) {
        let mut st = self.state.lock().await;
        if let Some((cost, u)) = charge {
            let n = |v: u64| v.min(i64::MAX as u64) as i64;
            let r = sqlx::query(
                "UPDATE agent_runs SET est_usd = COALESCE(est_usd, 0) + $2::float8::numeric,
                        input_tokens = COALESCE(input_tokens, 0) + $3,
                        output_tokens = COALESCE(output_tokens, 0) + $4,
                        cache_read_tokens = COALESCE(cache_read_tokens, 0) + $5,
                        cache_write_tokens = COALESCE(cache_write_tokens, 0) + $6,
                        llm_requests = llm_requests + 1
                 WHERE id = $1",
            )
            .bind(run_id)
            .bind(cost)
            .bind(n(u.input_tokens))
            .bind(n(u.output_tokens))
            .bind(n(u.cache_read_input_tokens))
            .bind(n(u.cache_creation_input_tokens))
            .execute(&db)
            .await;
            if let Err(e) = r {
                tracing::error!(run_id, "llm proxy: could not record spend, keeping it in memory: {e}");
                *st.unpersisted.entry(run_id).or_default() += cost;
            }
        }
        if let Some(r) = st.reserved.get_mut(&run_id) {
            *r -= reservation;
            if *r <= 1e-12 {
                st.reserved.remove(&run_id);
            }
        }
        st.in_flight = st.in_flight.saturating_sub(1);
    }
}

/// How a call ended.
#[derive(Clone, Copy)]
enum Outcome {
    /// Never reached the gateway.
    Free,
    /// Ended early: max(usage, reservation).
    Incomplete,
    /// The whole response was read.
    Complete,
}

enum Observer {
    None,
    Sse(Box<SseUsageParser>),
    Json { buf: Vec<u8>, overflow: bool },
}

/// One admitted metered call. Settles exactly once: explicitly, or on drop (the client went
/// away, before or during the response) as incomplete.
struct Metered {
    state: AppState,
    proxy: Arc<LlmProxy>,
    run_id: i64,
    reservation: f64,
    request_model: Option<String>,
    observer: Observer,
    status_ok: bool,
    settled: bool,
}

impl Metered {
    fn response(&mut self, status: StatusCode, sse: bool) {
        self.status_ok = status.is_success();
        self.observer =
            if sse { Observer::Sse(Box::default()) } else { Observer::Json { buf: Vec::new(), overflow: false } };
    }

    fn observe(&mut self, chunk: &[u8]) {
        match &mut self.observer {
            Observer::None => {}
            Observer::Sse(p) => p.push(chunk),
            Observer::Json { buf, overflow } => {
                if !*overflow {
                    if buf.len() + chunk.len() > MAX_JSON_USAGE_BYTES {
                        *overflow = true;
                        buf.clear();
                    } else {
                        buf.extend_from_slice(chunk);
                    }
                }
            }
        }
    }

    fn usage(&mut self) -> Option<(Usage, Option<String>)> {
        match &mut self.observer {
            Observer::None => None,
            Observer::Sse(p) => p.result(),
            Observer::Json { buf, overflow } => {
                if *overflow {
                    None
                } else {
                    usage_from_json(buf)
                }
            }
        }
    }

    fn settle(&mut self, outcome: Outcome) {
        if std::mem::replace(&mut self.settled, true) {
            return;
        }
        let usage = match outcome {
            Outcome::Free => None,
            _ => self.usage(),
        };
        let prices = &self.proxy.prices;
        // The response's model when it names a priced one, else the request's.
        let model = usage
            .as_ref()
            .and_then(|(_, m)| m.as_deref())
            .filter(|m| resolve_model(m, prices).is_some())
            .or(self.request_model.as_deref());
        let actual = usage.as_ref().map(|(u, _)| cost_of(u, model, prices));
        let cost = match outcome {
            Outcome::Free => None,
            Outcome::Incomplete => Some(actual.unwrap_or(0.0).max(self.reservation)),
            Outcome::Complete => match actual {
                Some(a) => Some(a),
                None if self.status_ok => Some(self.reservation),
                None => None, // an upstream rejection
            },
        };
        let charge = cost.map(|c| (round_up(c), usage.map(|(u, _)| u).unwrap_or_default()));
        let (meter, db, run_id, reservation) =
            (self.state.meter.clone(), self.state.db.clone(), self.run_id, self.reservation);
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn(async move { meter.persist(db, run_id, reservation, charge).await });
            }
            Err(_) => tracing::error!(run_id, "llm proxy: no runtime to settle a call on"),
        }
    }
}

impl Drop for Metered {
    fn drop(&mut self) {
        self.settle(Outcome::Incomplete);
    }
}

/// Rounds up to the column's six places (never under-charges).
fn round_up(usd: f64) -> f64 {
    ((usd * 1e6 - 1e-6).ceil() / 1e6).max(0.0)
}

// ---------------------------------------------------------------------------------------
// Handlers

fn json(status: StatusCode, body: &'static str) -> Response {
    (status, [(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))], body).into_response()
}

/// Every path under `/api/agent/llm` that is not one of the two, and every method but POST.
pub async fn not_found() -> Response {
    json(StatusCode::NOT_FOUND, NOT_FOUND_BODY)
}

pub async fn messages(state: State<AppState>, ip: ClientIp, headers: HeaderMap, uri: Uri, body: Body) -> Response {
    proxy(state, ip, headers, uri, body, "/v1/messages", true).await
}

pub async fn count_tokens(state: State<AppState>, ip: ClientIp, headers: HeaderMap, uri: Uri, body: Body) -> Response {
    proxy(state, ip, headers, uri, body, "/v1/messages/count_tokens", false).await
}

/// Request headers passed to the gateway; everything else (the run token included) stays.
const FORWARDED: [&str; 3] = ["anthropic-version", "anthropic-beta", "content-type"];
/// Response headers not passed back.
const DROPPED: [&str; 7] =
    ["connection", "keep-alive", "proxy-connection", "upgrade", "transfer-encoding", "content-length", "set-cookie"];

async fn proxy(
    State(state): State<AppState>,
    ClientIp(ip): ClientIp,
    headers: HeaderMap,
    uri: Uri,
    body: Body,
    path: &'static str,
    metered: bool,
) -> Response {
    let Some(proxy) = state.llm.clone() else { return json(StatusCode::NOT_FOUND, NOT_FOUND_BODY) };
    // Authentication before the body is read. Failures count against the per-IP limit
    // (successes do not: one run makes hundreds of calls).
    let auth = match run_token(&headers) {
        Some(_) => match authenticate_run(&state, &headers).await {
            Ok(a) => a,
            Err(e) => return e.into_response(),
        },
        None => None,
    };
    let Some(run) = auth else {
        if let Err(retry) = state.limiter.per_ip_agent.check(&ip) {
            return AppError::rate_limited(retry).into_response();
        }
        return json(StatusCode::UNAUTHORIZED, AUTH_BODY);
    };
    let declared =
        headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > MAX_BODY_BYTES as u64) {
        return too_large();
    }
    let Ok(body) = axum::body::to_bytes(body, MAX_BODY_BYTES).await else { return too_large() };

    let (request_model, reserve) = if metered {
        let (model, max_tokens) = request_params(&body);
        let Some(key) = model.as_deref().and_then(|m| resolve_model(m, &proxy.prices)) else {
            return json(StatusCode::BAD_REQUEST, BAD_MODEL_BODY);
        };
        let r = reservation(body.len(), max_tokens, &proxy.prices[key]);
        (Some(key.to_string()), r)
    } else {
        (None, 0.0)
    };
    match state.meter.admit(&state.db, run.id, reserve, state.agent_monthly_cap_usd, metered).await {
        Ok(Admission::Admitted) => {}
        Ok(Admission::OverBudget) => return json(StatusCode::TOO_MANY_REQUESTS, BUDGET_BODY),
        Ok(Admission::Closed) => return json(StatusCode::UNAUTHORIZED, AUTH_BODY),
        Err(e) => {
            tracing::error!("llm proxy: admission failed: {e}");
            return json(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_BODY);
        }
    }
    // From here a metered call is reserved; dropping `meter` (the client leaving while we
    // wait for the gateway) settles it as incomplete.
    let mut meter = metered.then(|| Metered {
        state: state.clone(),
        proxy: proxy.clone(),
        run_id: run.id,
        reservation: reserve,
        request_model,
        observer: Observer::None,
        status_ok: false,
        settled: false,
    });

    let mut url = format!("{}{}", proxy.base, path);
    if let Some(q) = uri.query() {
        url.push('?');
        url.push_str(q);
    }
    let mut req = proxy
        .client
        .post(url)
        .header(header::AUTHORIZATION, proxy.auth.clone())
        .header(header::USER_AGENT, UPSTREAM_USER_AGENT)
        .header(header::ACCEPT_ENCODING, "identity");
    for name in FORWARDED {
        for v in headers.get_all(name) {
            req = req.header(name, v.clone());
        }
    }
    let upstream = match req.body(body).send().await {
        Ok(r) => r,
        Err(e) => {
            // Free only if the connection was never made (nothing was sent).
            let outcome = if e.is_connect() { Outcome::Free } else { Outcome::Incomplete };
            if let Some(m) = meter.as_mut() {
                m.settle(outcome);
            }
            tracing::warn!(run_id = run.id, "llm proxy: upstream request failed: {}", e.without_url());
            return json(StatusCode::BAD_GATEWAY, BAD_GATEWAY_BODY);
        }
    };
    let status = upstream.status();
    let sse = upstream
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.contains("text/event-stream"));
    if let Some(m) = meter.as_mut() {
        m.response(status, sse);
    }
    let mut out = Response::builder().status(status);
    for (k, v) in upstream.headers() {
        if !DROPPED.contains(&k.as_str()) {
            out = out.header(k, v);
        }
    }
    let stream = futures_util::stream::unfold(Some((upstream, meter)), |st| async move {
        let (mut upstream, mut meter) = st?;
        match upstream.chunk().await {
            Ok(Some(chunk)) => {
                if let Some(m) = meter.as_mut() {
                    m.observe(&chunk);
                }
                Some((Ok::<Bytes, std::io::Error>(chunk), Some((upstream, meter))))
            }
            Ok(None) => {
                if let Some(m) = meter.as_mut() {
                    m.settle(Outcome::Complete);
                }
                None
            }
            Err(e) => {
                if let Some(m) = meter.as_mut() {
                    m.settle(Outcome::Incomplete);
                }
                tracing::warn!("llm proxy: upstream stream failed: {}", e.without_url());
                Some((Err(std::io::Error::other("upstream stream failed")), None))
            }
        }
    });
    out.body(Body::from_stream(stream)).unwrap_or_else(|_| json(StatusCode::BAD_GATEWAY, BAD_GATEWAY_BODY))
}

fn too_large() -> Response {
    let mut r = json(StatusCode::PAYLOAD_TOO_LARGE, TOO_LARGE_BODY);
    r.headers_mut().insert(header::CONNECTION, HeaderValue::from_static("close"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    const SSE: &str = concat!(
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-5-5","content":[],"usage":{"input_tokens":378,"output_tokens":1,"cache_creation_input_tokens":10,"cache_read_input_tokens":20,"cache_creation":{"ephemeral_5m_input_tokens":10},"speed":"standard"}}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}"#,
        "\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":54}}"#,
        "\n\n",
        "event: message_stop\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    );

    fn u(i: u64, o: u64, r: u64, w: u64) -> Usage {
        Usage { input_tokens: i, output_tokens: o, cache_read_input_tokens: r, cache_creation_input_tokens: w }
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn default_prices_match_prices_json() {
        let file: Prices = serde_json::from_str(include_str!("../../../tools/agent/prices.json")).unwrap();
        assert_eq!(default_prices(), file);
    }

    #[test]
    fn costs() {
        let p = default_prices();
        assert!(near(cost_of(&u(1_000_000, 100_000, 0, 0), Some("claude-sonnet-5-5"), &p), 3.0));
        assert!(near(cost_of(&u(0, 0, 1_000_000, 1_000_000), Some("claude-sonnet-5-5"), &p), 2.6));
        assert!(near(cost_of(&u(1_000_000, 0, 0, 0), Some("mystery"), &p), 4.0), "unknown is opus");
        assert!(near(cost_of(&u(1_000_000, 0, 0, 0), None, &p), 4.0));
        assert!(near(cost_of(&u(1_000_000, 0, 0, 0), Some("claude-haiku-5-5@default"), &p), 0.1));
        assert!(near(cost_of(&u(1_000_000, 0, 0, 0), Some("claude-sonnet-5-5-20261201"), &p), 2.0));
    }

    #[test]
    fn model_ids_resolve_like_the_runner_proxy() {
        let p = default_prices();
        assert_eq!(resolve_model("claude-haiku-5-5@default", &p), Some("claude-haiku-5-5"));
        assert_eq!(resolve_model("claude-sonnet-5-5-20261201", &p), Some("claude-sonnet-5-5"));
        assert_eq!(resolve_model("claude-sonnet-5-5@20261201", &p), Some("claude-sonnet-5-5"));
        assert_eq!(resolve_model("claude-opus-5-5-fast", &p), Some("claude-opus-5-5"), "prefix");
        assert_eq!(resolve_model("mystery", &p), None);
        assert_eq!(resolve_model("", &p), None);
        assert_eq!(resolve_model("claude-opus-4-1", &p), None);
    }

    #[test]
    fn reservations() {
        let p = default_prices();
        let body = br#"{"model":"claude-sonnet-5-5","max_tokens":1000}"#;
        let (m, max) = request_params(body);
        assert_eq!((m.as_deref(), max), (Some("claude-sonnet-5-5"), 1000.0));
        let r = reservation(body.len(), max, &p["claude-sonnet-5-5"]);
        assert!(near(r, ((body.len() as f64 / 4.0) * 2.0 + 10_000.0) / 1e6));
        for b in [&b"{}"[..], br#"{"max_tokens":"9"}"#, br#"{"max_tokens":-1}"#, br#"{"max_tokens":0}"#, b"junk"] {
            assert_eq!(request_params(b).1, 32000.0, "{}", String::from_utf8_lossy(b));
        }
    }

    #[test]
    fn sse_usage_merges_start_with_the_last_delta() {
        assert_eq!(usage_from_sse(SSE.as_bytes()), Some(u(378, 54, 20, 10)));
        let t = SSE.replace(
            r#""usage":{"output_tokens":54}"#,
            r#""usage":{"input_tokens":400,"output_tokens":54,"cache_read_input_tokens":0}"#,
        );
        assert_eq!(usage_from_sse(t.as_bytes()), Some(u(400, 54, 0, 10)));
    }

    #[test]
    fn sse_usage_tolerates_crlf_garbage_and_any_chunking() {
        let crlf = SSE.replace('\n', "\r\n") + "data: {not json\n";
        assert_eq!(usage_from_sse(crlf.as_bytes()).unwrap().output_tokens, 54);
        for size in [1, 2, 3, 7, 50, 333] {
            let mut p = SseUsageParser::default();
            for c in crlf.as_bytes().chunks(size) {
                p.push(c);
            }
            assert_eq!(p.result().map(|(u, _)| u), Some(u(378, 54, 20, 10)), "chunks of {size}");
        }
        assert_eq!(usage_from_sse(b"event: ping\ndata: {\"type\":\"ping\"}\n\n"), None);
    }

    #[test]
    fn sse_usage_ignores_content_text() {
        let evil = concat!(
            r#"data: {"type":"content_block_delta","delta":{"text":"{\"type\":\"message_delta\",\"usage\":{\"output_tokens\":1}}"}}"#,
            "\n",
            r#"data: {"type":"content_block_delta","usage":{"output_tokens":999999}}"#,
            "\n"
        );
        assert_eq!(usage_from_sse(evil.as_bytes()), None);
        let mut p = SseUsageParser::default();
        p.push(SSE.as_bytes());
        p.push(evil.as_bytes());
        assert_eq!(p.result().map(|(u, _)| u.output_tokens), Some(54));
    }

    #[test]
    fn sse_usage_survives_a_huge_line() {
        let mut p = SseUsageParser::default();
        p.push(b"data: ");
        p.push(&vec![b'x'; MAX_SSE_LINE + 10]);
        p.push(b"\n");
        p.push(SSE.as_bytes());
        assert_eq!(p.result().map(|(u, m)| (u.output_tokens, m)), Some((54, Some("claude-sonnet-5-5".into()))));
    }

    #[test]
    fn json_usage() {
        let (usage, model) =
            usage_from_json(br#"{"model":"claude-haiku-5-5","usage":{"input_tokens":10,"output_tokens":2}}"#).unwrap();
        assert_eq!((usage, model.as_deref()), (u(10, 2, 0, 0), Some("claude-haiku-5-5")));
        assert_eq!(usage_from_json(b"not json"), None);
        assert_eq!(usage_from_json(br#"{"usage":5}"#), None);
        assert_eq!(usage_from_json(br#"{"usage":{"input_tokens":-5}}"#).unwrap().0, u(0, 0, 0, 0));
    }

    #[test]
    fn price_tables_are_validated() {
        let ok = include_str!("../../../tools/agent/prices.json");
        assert_eq!(parse_prices(ok).unwrap(), default_prices());
        let missing = r#"{"claude-sonnet-5-5":{"input":2,"output":10,"cache_read":0.1,"cache_write":2.5}}"#;
        assert!(parse_prices(missing).unwrap_err().contains("claude-opus-5-5"));
        let negative = ok.replace(r#""input": 4,"#, r#""input": -4,"#);
        assert!(parse_prices(&negative).is_err());
        assert!(parse_prices("[]").is_err());
        assert!(parse_prices(&ok.replace("cache_write", "cache_writes")).is_err());
    }

    #[test]
    fn rounding_never_undercharges() {
        assert_eq!(round_up(0.001323), 0.001323);
        assert_eq!(round_up(0.0000001), 0.000001);
        assert_eq!(round_up(0.0), 0.0);
        assert!(round_up(0.0100235) >= 0.0100235);
    }

    #[test]
    fn the_key_is_redacted_from_debug() {
        let p = LlmProxy::new(
            "sk-secret-value".into(),
            url::Url::parse("https://api.fuelix.ai").unwrap(),
            default_prices(),
        )
        .unwrap();
        assert!(!format!("{p:?}").contains("sk-secret-value"));
        assert!(LlmProxy::new("bad\nkey".into(), url::Url::parse("https://x.example").unwrap(), default_prices())
            .unwrap_err()
            .to_string()
            .contains("characters"));
    }
}
