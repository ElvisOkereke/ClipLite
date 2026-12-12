//! The metered model proxy: `POST /api/agent/llm/v1/messages` (metered) and
//! `/api/agent/llm/v1/messages/count_tokens` (forwarded, not metered). Every other path under
//! `/api/agent/llm` is 404, with no normalisation. The caller authenticates with its run
//! token (`Authorization: Bearer` or `x-api-key`); the gateway key never leaves the server.
//!
//! The caller is assumed hostile: it holds a run token and may send anything.
//! - **Request policy (allowlists).** Only the top-level fields Claude Code 2.1.333 was seen
//!   to send, plus a few standard Messages fields, are accepted ([`ALLOWED_FIELDS`]); any
//!   other field gets a 400 that names it ([`request_policy`]). Inside, non-custom tools,
//!   document blocks, url/file sources, `file_id`, `tool_addition`/`tool_reference` blocks,
//!   1-hour cache TTLs and `context_management` edits other than clearing are refused too.
//!   `anthropic-beta` values not in [`ALLOWED_BETAS`] are dropped. The parsed body is
//!   re-serialised and forwarded, so the bytes checked are the bytes sent. A metered request
//!   whose model has no price is refused.
//! - **Reservation.** Before forwarding, a metered call reserves
//!   `(body_bytes / 4) * input_price + max_tokens * output_price` (max_tokens defaults to
//!   32000), at least [`RESERVATION_FLOOR_USD`]. The reservation is added to the run's
//!   `reserved_usd` in the database, in a transaction that checks the caps, before anything
//!   is forwarded; settlement moves it into `est_usd`. A crash leaves it counted, and
//!   startup charges whatever is left ([`recover_reservations`]).
//! - **Caps.** A call is refused (429, the Task 6 body) when the run's spend plus its
//!   reservations plus this one would pass the run's cap, or when this month's spend plus
//!   reservations plus this one would pass the monthly cap. A run has at most
//!   [`MAX_IN_FLIGHT_PER_RUN`] metered calls and one `count_tokens` call in flight (429
//!   beyond). Streams are cut off once the running cost of the run's in-flight calls passes
//!   what the run has left.
//! - **Usage** is read from the response only: the JSON `usage`, or the SSE `message_start`
//!   and `message_delta` events (incrementally, never from content text). When
//!   `usage.iterations` is present, every iteration is charged at its own model's price;
//!   otherwise the top-level usage is. A priced response model is used for pricing; an
//!   unpriced one costs the higher of the request model and opus. Haiku's long-context tier
//!   applies above 100K input + cache tokens; 1-hour cache writes cost 2x input; usage that
//!   reports a non-standard speed or server tool use costs six times its usage (at least
//!   the reservation).
//! - **Settlement** happens exactly once. A complete response costs its usage; a complete
//!   2xx without usage costs the reservation; a complete non-2xx without usage is free.
//!   Any incomplete call (client gone, upstream reset, timeout, cut off) costs
//!   max(usage, reservation). Only a failure to connect is free.
//! - **Memory.** At most [`BODY_PERMITS`] request bodies are being read at once (at most
//!   [`MAX_BODY_PERMITS_PER_RUN`] per run), each within [`BODY_DEADLINE`]; others wait up to
//!   [`BODY_WAIT`] and then get 503. The permit is released as soon as the body is buffered.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio::sync::Semaphore;

use crate::auth::ClientIp;
use crate::error::AppError;
use crate::ratelimit::TokenBuckets;
use crate::routes::agent::{authenticate_run, run_token};
use crate::AppState;

/// Largest accepted request body (1M tokens of text is about 4 MB; the rest is headroom
/// for images).
pub const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// Most weighted JSON values a metered body may contain (counted before parsing, see
/// [`json_value_count`]: `{` weighs [`OBJECT_WEIGHT`], `[` weighs [`ARRAY_WEIGHT`], `,` and
/// `:` weigh 1). A parsed `Value` is 32 bytes (serde_json without `preserve_order`, so an
/// object is a `BTreeMap<String, Value>` whose leaf node is about 640 B once allocated).
/// Worst cases, for one parse at a time:
/// - single-key objects, `[{"":0},...]`: 22 units each, so about 45k objects of about
///   700 B (node, outer slot, key) = about 32 MiB;
/// - a flat array, `[0,0,...]`: 1M x 32 B = 32 MiB (about 48 MiB during the last `Vec`
///   doubling); 1-byte strings, `["a",...]`, add a small heap string each: about 64 MiB;
/// - wide objects: each key/value pair weighs 2 and costs its share of a half-to-full node
///   (56 B slot, about 90-110 B at B-tree fill) plus its key's heap string: about 60-75 MiB;
/// - nested arrays, `[[0],...]`: 3 units for a 4-slot `Vec` (128 B) plus its slot: about
///   50 MiB.
///
/// So a parse stays under about 75 MiB of `Value`, about 95 MiB with the 16 MiB raw body and
/// the re-serialised copy. A realistic Claude Code request (a 200 KB system prompt, 40 tools,
/// 100 messages) weighs about 20k: its bulk is long strings, which count nothing.
pub const MAX_JSON_VALUES: usize = 1_000_000;
/// Weight of `{` in [`json_value_count`]: a map allocates a whole B-tree node (about 640 B,
/// 20 `Value`s' worth) for its first key.
pub const OBJECT_WEIGHT: usize = 20;
/// Weight of `[` in [`json_value_count`]: an array's first push allocates 4 slots.
pub const ARRAY_WEIGHT: usize = 2;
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
/// Every metered call reserves at least this much.
pub const RESERVATION_FLOOR_USD: f64 = 0.50;
/// Metered calls one run may have in flight (ruling R14).
///
/// Residual bound, accepted: input tokens are billed by the gateway before any usage is
/// visible, and the stream cut-off only sees `message_start`. So beyond its cap a run can
/// overshoot by roughly what its in-flight calls' input costs above their reservations:
/// about 2 x one call's input (for example 2 x ~$4-5 for 1M opus input tokens), on top of
/// the reservation floor. Output is bounded by the reserved `max_tokens`.
pub const MAX_IN_FLIGHT_PER_RUN: usize = 2;
/// `count_tokens` calls one run may have in flight.
pub const MAX_COUNT_IN_FLIGHT_PER_RUN: usize = 1;
/// Body permits one run may hold at once (of [`BODY_PERMITS`]).
pub const MAX_BODY_PERMITS_PER_RUN: usize = 2;
/// How long reading a request body may take (408 after).
pub const BODY_DEADLINE: Duration = Duration::from_secs(30);
/// Request bodies buffered at once (across all runs), and how long a request waits for a slot.
pub const BODY_PERMITS: usize = 4;
pub const BODY_WAIT: Duration = Duration::from_secs(10);
/// `count_tokens` calls per run per hour (60 a minute).
pub const COUNT_TOKENS_PER_HOUR: u32 = 3600;
/// Failed run-token authentications per client IP per hour (its own limiter, so a noisy
/// runner cannot lock out the ledger routes).
pub const AUTH_FAILURES_PER_HOUR: u32 = 30;
/// Top-level request fields accepted on `/v1/messages`: those Claude Code 2.1.333 sends
/// (captured from a real run) plus the standard Messages fields it uses for side calls.
/// Anything else (`fallbacks`, `thread`, `speed`, `mcp_servers`, `service_tier`,
/// `inference_geo`, `container`, top-level `cache_control`, ...) gets 400.
pub const ALLOWED_FIELDS: [&str; 15] = [
    "model",
    "messages",
    "system",
    "tools",
    "metadata",
    "max_tokens",
    "thinking",
    "context_management",
    "output_config",
    "stream",
    "tool_choice",
    "temperature",
    "top_p",
    "top_k",
    "stop_sequences",
];
/// Keys a message may carry (Claude Code sends per-turn `output_config` on system turns).
pub const ALLOWED_MESSAGE_KEYS: [&str; 3] = ["role", "content", "output_config"];
/// `context_management` edits that only remove context (Claude Code sends
/// `clear_thinking_20251015`); compaction and anything else is refused.
pub const ALLOWED_CONTEXT_EDITS: [&str; 2] = ["clear_thinking_", "clear_tool_uses_"];
/// `anthropic-beta` values forwarded: exactly those Claude Code 2.1.333 sends. Others are
/// dropped.
pub const ALLOWED_BETAS: [&str; 7] = [
    "claude-code-20250219",
    "interleaved-thinking-2025-05-14",
    "context-management-2025-06-27",
    "per-turn-control-2026-07-01",
    "mid-conversation-tool-changes-2026-07-01",
    "thinking-token-count-2026-05-13",
    "effort-2025-11-24",
];
/// Spend whose usage reports a feature the policy should have refused costs this many times
/// its usage price.
pub const FLAGGED_USAGE_FACTOR: f64 = 6.0;
/// Serialises admissions (`pg_advisory_xact_lock`), so the month's total is read and
/// reserved atomically.
const SPEND_LOCK_KEY: i64 = 0x636c_6970_5f73_7064; // "clip_spd"

/// JSON responses larger than this are passed through but not parsed for usage (a 2xx is
/// then charged its reservation).
const MAX_JSON_USAGE_BYTES: usize = 8 * 1024 * 1024;
/// SSE lines longer than this are skipped (usage events are small).
const MAX_SSE_LINE: usize = 1024 * 1024;

pub const BUDGET_BODY: &str =
    r#"{"type":"error","error":{"type":"rate_limit_error","message":"agent run budget reached"}}"#;
pub const CONCURRENCY_BODY: &str =
    r#"{"type":"error","error":{"type":"rate_limit_error","message":"too many concurrent agent model calls"}}"#;
pub const COUNT_RATE_BODY: &str =
    r#"{"type":"error","error":{"type":"rate_limit_error","message":"too many count_tokens calls"}}"#;
pub const BODY_TIMEOUT_BODY: &str =
    r#"{"type":"error","error":{"type":"timeout_error","message":"request body not received in time"}}"#;
pub const TOO_MANY_VALUES_BODY: &str =
    r#"{"type":"error","error":{"type":"request_too_large","message":"request body has too many JSON values"}}"#;
pub const BUSY_BODY: &str = r#"{"type":"error","error":{"type":"overloaded_error","message":"agent proxy busy"}}"#;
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
    /// Higher prices for calls whose input + cache tokens exceed `above_tokens`.
    #[serde(default)]
    pub long_context: Option<LongContextPrice>,
}

/// A long-context price tier (USD per million tokens).
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LongContextPrice {
    pub above_tokens: u64,
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

/// The four rates that apply to one call.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rates {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

impl ModelPrice {
    /// The rates for a call with `context_tokens` of input + cache tokens.
    pub fn rates(&self, context_tokens: f64) -> Rates {
        match self.long_context {
            Some(lc) if context_tokens > lc.above_tokens as f64 => {
                Rates { input: lc.input, output: lc.output, cache_read: lc.cache_read, cache_write: lc.cache_write }
            }
            _ => Rates {
                input: self.input,
                output: self.output,
                cache_read: self.cache_read,
                cache_write: self.cache_write,
            },
        }
    }
}

pub type Prices = BTreeMap<String, ModelPrice>;

/// The Global Constraints table (the base values of the retired `tools/agent/prices.json`), plus
/// haiku-5-5's long-context tier above 100K tokens (ruling R9).
pub fn default_prices() -> Prices {
    let p = |input, output, cache_read, cache_write| ModelPrice {
        input,
        output,
        cache_read,
        cache_write,
        long_context: None,
    };
    let mut haiku = p(0.10, 0.50, 0.01, 0.125);
    haiku.long_context = Some(LongContextPrice {
        above_tokens: 100_000,
        input: 0.50,
        output: 2.50,
        cache_read: 0.05,
        cache_write: 0.625,
    });
    BTreeMap::from([
        ("claude-sonnet-5-5".to_string(), p(2.0, 10.0, 0.10, 2.50)),
        ("claude-opus-5-5".to_string(), p(4.0, 20.0, 0.20, 5.00)),
        ("claude-haiku-5-5".to_string(), haiku),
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
        let mut fields = vec![
            ("input", p.input),
            ("output", p.output),
            ("cache_read", p.cache_read),
            ("cache_write", p.cache_write),
        ];
        if let Some(lc) = p.long_context {
            fields.extend([
                ("long_context.input", lc.input),
                ("long_context.output", lc.output),
                ("long_context.cache_read", lc.cache_read),
                ("long_context.cache_write", lc.cache_write),
            ]);
        }
        for (f, v) in fields {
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_input_tokens: u64,
    pub cache_creation_input_tokens: u64,
    /// The part of `cache_creation_input_tokens` written with a 1-hour TTL.
    pub cache_write_1h_tokens: u64,
    /// The usage reports a non-standard speed or server tool use (features the policy
    /// refuses); such a call is charged pessimistically.
    pub flagged: bool,
    /// `usage.iterations` (compaction, advisor or fallback passes and the message itself),
    /// when the response reports them; empty otherwise. When present they are what is
    /// charged, each at its own model.
    pub iterations: Vec<Iteration>,
}

/// One entry of `usage.iterations`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Iteration {
    pub usage: Usage,
    pub model: Option<String>,
}

impl Usage {
    /// Whether the call or any of its iterations is flagged (a non-message iteration, or a
    /// non-standard speed or server tool use anywhere). Such a call costs at least its
    /// reservation.
    pub fn any_flagged(&self) -> bool {
        self.flagged || self.iterations.iter().any(|it| it.usage.flagged)
    }

    /// The token counts that were billed: the sum of the iterations when there are any.
    pub fn totals(&self) -> Usage {
        if self.iterations.is_empty() {
            return Usage { iterations: Vec::new(), ..self.clone() };
        }
        let mut t = Usage { flagged: self.flagged, ..Default::default() };
        for it in &self.iterations {
            t.input_tokens += it.usage.input_tokens;
            t.output_tokens += it.usage.output_tokens;
            t.cache_read_input_tokens += it.usage.cache_read_input_tokens;
            t.cache_creation_input_tokens += it.usage.cache_creation_input_tokens;
            t.cache_write_1h_tokens += it.usage.cache_write_1h_tokens;
        }
        t
    }
}

/// Usage fields that were present (a `message_delta` overrides only what it carries).
#[derive(Debug, Clone, Default)]
struct PartialUsage {
    vals: [Option<u64>; 5],
    flagged: bool,
    iterations: Option<Vec<Iteration>>,
}

const USAGE_KEYS: [&str; 4] =
    ["input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"];

fn count(v: Option<&Value>) -> Option<u64> {
    v.and_then(Value::as_f64).filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 1e15) as u64)
}

impl PartialUsage {
    fn pick(v: Option<&Value>) -> Self {
        let mut out = PartialUsage::default();
        if let Some(o) = v.and_then(Value::as_object) {
            for (i, k) in USAGE_KEYS.iter().enumerate() {
                out.vals[i] = count(o.get(*k));
            }
            out.vals[4] = count(o.get("cache_creation").and_then(|c| c.get("ephemeral_1h_input_tokens")));
            let speed = o.get("speed").and_then(Value::as_str).is_some_and(|s| s != "standard");
            let server_tools = o
                .get("server_tool_use")
                .and_then(Value::as_object)
                .is_some_and(|t| t.values().any(|n| n.as_f64().is_some_and(|n| n > 0.0)));
            out.flagged = speed || server_tools;
            out.iterations = o.get("iterations").and_then(Value::as_array).filter(|a| !a.is_empty()).map(|a| {
                a.iter()
                    .map(|it| {
                        let mut usage = PartialUsage::merge(&PartialUsage::default(), &PartialUsage::pick(Some(it)));
                        // Anything but the message itself (compaction, advisor, fallback
                        // passes) is a feature the policy refuses: charged 6x.
                        if it.get("type").and_then(Value::as_str) != Some("message") {
                            usage.flagged = true;
                        }
                        Iteration { usage, model: it.get("model").and_then(Value::as_str).map(str::to_string) }
                    })
                    .collect()
            });
        }
        out
    }

    fn merge(start: &Self, delta: &Self) -> Usage {
        let f = |i: usize| delta.vals[i].or(start.vals[i]).unwrap_or(0);
        let iterations = delta.iterations.clone().or_else(|| start.iterations.clone()).unwrap_or_default();
        // A flagged iteration is charged 6x on its own (see `Metered::usage_cost`).
        let flagged = start.flagged || delta.flagged;
        Usage {
            input_tokens: f(0),
            output_tokens: f(1),
            cache_read_input_tokens: f(2),
            cache_creation_input_tokens: f(3),
            cache_write_1h_tokens: f(4),
            flagged,
            iterations,
        }
    }
}

/// Cost of `usage` at `model`'s price (an unknown model costs as opus), with the
/// long-context tier and 1-hour cache writes at 2x input.
pub fn cost_of(usage: &Usage, model: Option<&str>, prices: &Prices) -> f64 {
    let context = (usage.input_tokens + usage.cache_read_input_tokens + usage.cache_creation_input_tokens) as f64;
    let r = price_of(model, prices).rates(context);
    let one_hour = usage.cache_write_1h_tokens.min(usage.cache_creation_input_tokens) as f64;
    (usage.input_tokens as f64 * r.input
        + usage.output_tokens as f64 * r.output
        + usage.cache_read_input_tokens as f64 * r.cache_read
        + usage.cache_creation_input_tokens as f64 * r.cache_write
        + one_hour * (2.0 * r.input - r.cache_write).max(0.0))
        / 1e6
}

/// The worst case of a request: its body as input tokens (4 bytes each) plus `max_tokens`
/// of output, at least [`RESERVATION_FLOOR_USD`].
pub fn reservation(body_len: usize, max_tokens: f64, price: &ModelPrice) -> f64 {
    let input = body_len as f64 / 4.0;
    let r = price.rates(input);
    ((input * r.input + max_tokens * r.output) / 1e6).max(RESERVATION_FLOOR_USD)
}

/// The request's `model` and `max_tokens` (32000 unless a positive number).
pub fn request_params(body: &Value) -> (Option<String>, f64) {
    let model = body.get("model").and_then(Value::as_str).map(str::to_string);
    let max = body.get("max_tokens").and_then(Value::as_f64).filter(|n| n.is_finite() && *n > 0.0);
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

    /// The usage of the complete lines so far, or `None` if no usage event was seen.
    pub fn current(&self) -> Option<(Usage, Option<String>)> {
        self.seen.then(|| (PartialUsage::merge(&self.start, &self.delta), self.model.clone()))
    }

    /// The usage so far (a trailing unterminated line included), or `None` if no usage
    /// event was seen.
    pub fn result(&mut self) -> Option<(Usage, Option<String>)> {
        if !self.line.is_empty() && !self.skipping {
            let line = std::mem::take(&mut self.line);
            self.line_done(&line);
        }
        self.current()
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
// Request policy

/// A short, log- and JSON-safe rendering of a client value.
fn shown(v: &Value) -> String {
    match v.as_str() {
        Some(s) => s.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')).take(64).collect(),
        None => "non-string".into(),
    }
}

fn shown_key(k: &str) -> String {
    shown(&Value::String(k.to_string()))
}

fn one_hour_ttl(block: &Value) -> bool {
    block.get("cache_control").and_then(|c| c.get("ttl")).and_then(Value::as_str) == Some("1h")
}

/// Content blocks (`messages[i].content`, `system`, nested `tool_result` content).
fn check_blocks(blocks: &[Value], path: &str) -> Result<(), String> {
    for (j, b) in blocks.iter().enumerate() {
        let p = format!("{path}[{j}]");
        if let Some(t) =
            b.get("type").filter(|t| matches!(t.as_str(), Some("document" | "tool_addition" | "tool_reference")))
        {
            return Err(format!("{p}.type={}", shown(t)));
        }
        if let Some(src) = b.get("source") {
            if let Some(t) = src.get("type").filter(|t| matches!(t.as_str(), Some("url" | "file"))) {
                return Err(format!("{p}.source.type={}", shown(t)));
            }
            if src.get("file_id").is_some() {
                return Err(format!("{p}.source.file_id"));
            }
        }
        if b.get("file_id").is_some() {
            return Err(format!("{p}.file_id"));
        }
        if one_hour_ttl(b) {
            return Err(format!("{p}.cache_control.ttl=1h"));
        }
        if let Some(inner) = b.get("content").and_then(Value::as_array) {
            check_blocks(inner, &format!("{p}.content"))?;
        }
    }
    Ok(())
}

/// Rulings R9 and R13: refuses what the meter cannot price or bound. `Err` names the field.
pub fn request_policy(body: &Value) -> Result<(), String> {
    let Some(o) = body.as_object() else { return Ok(()) };
    if let Some(k) = o.keys().find(|k| !ALLOWED_FIELDS.contains(&k.as_str())) {
        return Err(shown_key(k));
    }
    if let Some(cm) = o.get("context_management") {
        let Some(cm) = cm.as_object() else { return Err("context_management".into()) };
        if let Some(k) = cm.keys().find(|k| k.as_str() != "edits") {
            return Err(format!("context_management.{}", shown_key(k)));
        }
        for (i, e) in cm.get("edits").and_then(Value::as_array).into_iter().flatten().enumerate() {
            let ty = e.get("type").and_then(Value::as_str).unwrap_or_default();
            if !ALLOWED_CONTEXT_EDITS.iter().any(|prefix| ty.starts_with(prefix)) {
                return Err(format!("context_management.edits[{i}].type={}", shown_key(ty)));
            }
        }
    }
    if let Some(tools) = o.get("tools").and_then(Value::as_array) {
        for (i, t) in tools.iter().enumerate() {
            if let Some(ty) = t.get("type").filter(|ty| ty.as_str() != Some("custom")) {
                return Err(format!("tools[{i}].type={}", shown(ty)));
            }
            if one_hour_ttl(t) {
                return Err(format!("tools[{i}].cache_control.ttl=1h"));
            }
        }
    }
    if let Some(system) = o.get("system").and_then(Value::as_array) {
        check_blocks(system, "system")?;
    }
    if let Some(messages) = o.get("messages").and_then(Value::as_array) {
        for (i, m) in messages.iter().enumerate() {
            if let Some(k) = m.as_object().and_then(|m| m.keys().find(|k| !ALLOWED_MESSAGE_KEYS.contains(&k.as_str())))
            {
                return Err(format!("messages[{i}].{}", shown_key(k)));
            }
            if let Some(content) = m.get("content").and_then(Value::as_array) {
                check_blocks(content, &format!("messages[{i}].content"))?;
            }
        }
    }
    Ok(())
}

/// An upper bound on the memory `bytes` would parse into, in `Value`-sized units: one, plus
/// [`OBJECT_WEIGHT`] per `{`, [`ARRAY_WEIGHT`] per `[` and one per `,` and `:` outside
/// strings (string contents, escapes included, are skipped). Every value but the first
/// follows one of those, so it also bounds the value count. `None` as soon as it passes
/// `limit`. Linear, allocation-free, and never fooled by brackets or quotes inside strings.
pub fn json_value_count(bytes: &[u8], limit: usize) -> Option<usize> {
    let mut n = 1usize;
    let mut in_string = false;
    let mut escaped = false;
    for &b in bytes {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' | b',' | b':' => {
                n += match b {
                    b'{' => OBJECT_WEIGHT,
                    b'[' => ARRAY_WEIGHT,
                    _ => 1,
                };
                if n > limit {
                    return None;
                }
            }
            _ => {}
        }
    }
    Some(n)
}

fn policy_error(field: &str) -> Response {
    let body = json!({ "type": "error", "error": {
        "type": "invalid_request_error",
        "message": format!("the agent proxy does not allow {field}"),
    }});
    (StatusCode::BAD_REQUEST, [(header::CONTENT_TYPE, HeaderValue::from_static("application/json"))], body.to_string())
        .into_response()
}

/// The `anthropic-beta` values to forward: every comma-separated value of every header that
/// is in [`ALLOWED_BETAS`]. `None` when nothing is left.
pub fn filter_betas<'a>(values: impl Iterator<Item = &'a HeaderValue>) -> Option<HeaderValue> {
    let mut kept: Vec<&str> = Vec::new();
    for v in values {
        let Ok(s) = v.to_str() else { continue };
        for beta in s.split(',').map(str::trim).filter(|b| !b.is_empty()) {
            match ALLOWED_BETAS.iter().find(|a| a.eq_ignore_ascii_case(beta)) {
                Some(a) if !kept.contains(a) => kept.push(a),
                Some(_) => {}
                None => {
                    let name = shown_key(beta);
                    tracing::info!("llm proxy: dropped anthropic-beta {name:?}");
                }
            }
        }
    }
    if kept.is_empty() {
        None
    } else {
        HeaderValue::from_str(&kept.join(",")).ok()
    }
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

/// Per-instance limits around the database-backed spend: in-flight calls per run, buffered
/// bodies, the shared running cost of a run's streams, and two rate limits.
pub struct Meter {
    runs: std::sync::Mutex<HashMap<i64, RunState>>,
    next_call: AtomicU64,
    /// Admitted metered calls whose settlement has not been written yet.
    pending: AtomicUsize,
    bodies: Arc<Semaphore>,
    /// One parse (and re-serialisation) of a metered body at a time.
    parse: Arc<Semaphore>,
    body_wait: Duration,
    body_deadline: Duration,
    count_tokens: TokenBuckets<i64>,
    auth_failures: TokenBuckets<String>,
}

#[derive(Default)]
struct RunState {
    metered: usize,
    counting: usize,
    permits: usize,
    /// Running cost of each in-flight metered call (from the usage seen so far).
    running: HashMap<u64, f64>,
}

impl RunState {
    fn idle(&self) -> bool {
        self.metered == 0 && self.counting == 0 && self.permits == 0 && self.running.is_empty()
    }
}

impl Default for Meter {
    fn default() -> Self {
        Meter::with_limits(BODY_PERMITS, BODY_WAIT)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotKind {
    Metered,
    Count,
}

/// One of a run's in-flight slots, released on drop.
struct RunSlot {
    meter: Arc<Meter>,
    run_id: i64,
    kind: SlotKind,
    call: u64,
}

impl Drop for RunSlot {
    fn drop(&mut self) {
        self.meter.with_run(self.run_id, |r| {
            match self.kind {
                SlotKind::Metered => r.metered -= 1,
                SlotKind::Count => r.counting -= 1,
            }
            r.running.remove(&self.call);
        });
    }
}

/// A body permit: one of [`BODY_PERMITS`], counted against the run's share.
struct BodyPermit {
    meter: Arc<Meter>,
    run_id: i64,
    _global: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl Drop for BodyPermit {
    fn drop(&mut self) {
        self.meter.with_run(self.run_id, |r| r.permits -= 1);
    }
}

enum Admission {
    /// Reserved; `headroom` is the run's cap minus its persisted spend at admission.
    Admitted {
        headroom: f64,
    },
    OverBudget,
    /// The run finished or its token expired since authentication.
    Closed,
}

impl Meter {
    /// A meter with `body_permits` buffered bodies, each request waiting up to `body_wait`.
    pub fn with_limits(body_permits: usize, body_wait: Duration) -> Self {
        Meter {
            runs: Default::default(),
            next_call: AtomicU64::new(1),
            pending: AtomicUsize::new(0),
            bodies: Arc::new(Semaphore::new(body_permits)),
            parse: Arc::new(Semaphore::new(1)),
            body_wait,
            body_deadline: BODY_DEADLINE,
            count_tokens: TokenBuckets::new(COUNT_TOKENS_PER_HOUR),
            auth_failures: TokenBuckets::new(AUTH_FAILURES_PER_HOUR),
        }
    }

    /// The same meter with another body deadline (tests).
    pub fn with_body_deadline(mut self, deadline: Duration) -> Self {
        self.body_deadline = deadline;
        self
    }

    /// Takes the parse permit (tests: shows that parses wait for it).
    pub async fn parse_permit(&self) -> tokio::sync::OwnedSemaphorePermit {
        self.parse.clone().acquire_owned().await.expect("the parse semaphore is never closed")
    }

    /// Metered calls admitted but not yet settled in the database.
    pub async fn in_flight(&self) -> usize {
        self.pending.load(Ordering::SeqCst)
    }

    /// Runs `f` on the run's state and forgets the state once it is idle.
    fn with_run<T>(&self, run_id: i64, f: impl FnOnce(&mut RunState) -> T) -> T {
        let mut runs = self.runs.lock().unwrap_or_else(|p| p.into_inner());
        let state = runs.entry(run_id).or_default();
        let out = f(state);
        if state.idle() {
            runs.remove(&run_id);
        }
        out
    }

    fn take_slot(self: &Arc<Self>, run_id: i64, kind: SlotKind) -> Option<RunSlot> {
        let ok = self.with_run(run_id, |r| match kind {
            SlotKind::Metered if r.metered < MAX_IN_FLIGHT_PER_RUN => {
                r.metered += 1;
                true
            }
            SlotKind::Count if r.counting < MAX_COUNT_IN_FLIGHT_PER_RUN => {
                r.counting += 1;
                true
            }
            _ => false,
        });
        let call = self.next_call.fetch_add(1, Ordering::Relaxed);
        ok.then(|| RunSlot { meter: self.clone(), run_id, kind, call })
    }

    /// A body permit for `run_id`: `None` when the run already holds its share, or when no
    /// permit frees up within the wait.
    async fn body_permit(self: &Arc<Self>, run_id: i64) -> Option<BodyPermit> {
        let claimed = self.with_run(run_id, |r| {
            if r.permits >= MAX_BODY_PERMITS_PER_RUN {
                return false;
            }
            r.permits += 1;
            true
        });
        if !claimed {
            return None;
        }
        // Dropping the claim (timeout, or the client leaving while we wait) returns the share.
        let mut permit = BodyPermit { meter: self.clone(), run_id, _global: None };
        match tokio::time::timeout(self.body_wait, self.bodies.clone().acquire_owned()).await {
            Ok(Ok(p)) => {
                permit._global = Some(p);
                Some(permit)
            }
            _ => None,
        }
    }

    /// Records a call's running cost and returns the run's total over its in-flight calls.
    fn share_running(&self, run_id: i64, call: u64, cost: f64) -> f64 {
        self.with_run(run_id, |r| {
            r.running.insert(call, cost);
            r.running.values().sum()
        })
    }
}

/// Checks both caps against the persisted spend and reservations and, if the call fits,
/// adds `reservation` to the run's `reserved_usd`, all in one transaction under a global
/// advisory lock (so concurrent admissions see each other).
async fn admit(db: &PgPool, run_id: i64, reservation: f64, monthly_cap: f64) -> Result<Admission, sqlx::Error> {
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(SPEND_LOCK_KEY).execute(&mut *tx).await?;
    let row: Option<(f64, f64, Option<f64>, bool)> = sqlx::query_as(
        "SELECT COALESCE(est_usd, 0)::float8, reserved_usd::float8, cap_usd::float8,
                finished_at IS NULL AND token_expires_at > now()
         FROM agent_runs WHERE id = $1 FOR UPDATE",
    )
    .bind(run_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((spent, reserved, cap, live)) = row else { return Ok(Admission::Closed) };
    if !live {
        return Ok(Admission::Closed);
    }
    let Some(cap) = cap else { return Ok(Admission::OverBudget) };
    let month: f64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(COALESCE(est_usd, 0) + reserved_usd), 0)::float8 FROM agent_runs
         WHERE started_at >= date_trunc('month', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'",
    )
    .fetch_one(&mut *tx)
    .await?;
    let used = spent + reserved;
    if spent >= cap || used + reservation > cap || month >= monthly_cap || month + reservation > monthly_cap {
        return Ok(Admission::OverBudget);
    }
    if reservation > 0.0 {
        sqlx::query("UPDATE agent_runs SET reserved_usd = reserved_usd + $2::float8::numeric WHERE id = $1")
            .bind(run_id)
            .bind(reservation)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(Admission::Admitted { headroom: cap - spent })
}

/// Releases a reservation and records a charge (if any) in one statement. On failure the
/// reservation stays in the database: still counted, and charged at the next startup.
async fn persist(meter: Arc<Meter>, db: PgPool, run_id: i64, reservation: f64, charge: Option<(f64, Usage)>) {
    let n = |v: u64| v.min(i64::MAX as u64) as i64;
    let r =
        match charge {
            Some((cost, u)) => {
                sqlx::query(
                    "UPDATE agent_runs SET reserved_usd = GREATEST(reserved_usd - $2::float8::numeric, 0),
                        est_usd = COALESCE(est_usd, 0) + $3::float8::numeric,
                        input_tokens = COALESCE(input_tokens, 0) + $4,
                        output_tokens = COALESCE(output_tokens, 0) + $5,
                        cache_read_tokens = COALESCE(cache_read_tokens, 0) + $6,
                        cache_write_tokens = COALESCE(cache_write_tokens, 0) + $7,
                        llm_requests = llm_requests + 1
                 WHERE id = $1",
                )
                .bind(run_id)
                .bind(reservation)
                .bind(cost)
                .bind(n(u.input_tokens))
                .bind(n(u.output_tokens))
                .bind(n(u.cache_read_input_tokens))
                .bind(n(u.cache_creation_input_tokens))
                .execute(&db)
                .await
            }
            None => sqlx::query(
                "UPDATE agent_runs SET reserved_usd = GREATEST(reserved_usd - $2::float8::numeric, 0) WHERE id = $1",
            )
            .bind(run_id)
            .bind(reservation)
            .execute(&db)
            .await,
        };
    if let Err(e) = r {
        tracing::error!(run_id, "llm proxy: could not settle a call; its reservation stays counted: {e}");
    }
    meter.pending.fetch_sub(1, Ordering::SeqCst);
}

/// Startup: a reservation left by a crash (or a failed settlement) is charged as spend.
/// Returns the number of runs charged.
pub async fn recover_reservations(db: &PgPool) -> Result<u64, sqlx::Error> {
    let r = sqlx::query(
        "UPDATE agent_runs SET est_usd = COALESCE(est_usd, 0) + reserved_usd, reserved_usd = 0 WHERE reserved_usd > 0",
    )
    .execute(db)
    .await?;
    Ok(r.rows_affected())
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
    /// The run's cap minus its persisted spend at admission. A stream is cut off when the
    /// running cost of all the run's in-flight calls passes it. (A call that settles while
    /// this one streams leaves the running total, and its charge is not in this figure:
    /// part of the accepted residual documented at [`MAX_IN_FLIGHT_PER_RUN`].)
    headroom: f64,
    request_model: Option<String>,
    observer: Observer,
    status_ok: bool,
    settled: bool,
    slot: RunSlot,
}

impl Metered {
    fn response(&mut self, status: StatusCode, sse: bool) {
        self.status_ok = status.is_success();
        self.observer =
            if sse { Observer::Sse(Box::default()) } else { Observer::Json { buf: Vec::new(), overflow: false } };
    }

    /// Feeds a response chunk; `true` when the run's running cost has passed its headroom.
    fn observe(&mut self, chunk: &[u8]) -> bool {
        let current = match &mut self.observer {
            Observer::None => None,
            Observer::Sse(p) => {
                p.push(chunk);
                p.current()
            }
            Observer::Json { buf, overflow } => {
                if !*overflow {
                    if buf.len() + chunk.len() > MAX_JSON_USAGE_BYTES {
                        *overflow = true;
                        buf.clear();
                    } else {
                        buf.extend_from_slice(chunk);
                    }
                }
                None
            }
        };
        let Some((u, m)) = current else { return false };
        let mut cost = self.usage_cost(&u, m.as_deref());
        if u.flagged {
            cost *= FLAGGED_USAGE_FACTOR;
        }
        self.state.meter.share_running(self.run_id, self.slot.call, cost) > self.headroom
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

    /// One block of usage: at the response's model when it has a price; for an unpriced
    /// one, the higher of the request model and the fallback; without one, the request model.
    fn flat_cost(&self, u: &Usage, model: Option<&str>) -> f64 {
        let prices = &self.proxy.prices;
        let by_request = cost_of(u, self.request_model.as_deref(), prices);
        match model.filter(|m| !m.is_empty()) {
            Some(m) if resolve_model(m, prices).is_some() => cost_of(u, Some(m), prices),
            Some(_) => by_request.max(cost_of(u, None, prices)),
            None => by_request,
        }
    }

    /// The whole usage: the sum of `usage.iterations` (each at its own model, or the
    /// response's) when present, else the top-level counts (ruling R13).
    /// Flagged iterations cost [`FLAGGED_USAGE_FACTOR`] times their price, and the sum is never
    /// less than the top-level usage would cost.
    fn usage_cost(&self, u: &Usage, response_model: Option<&str>) -> f64 {
        let top = self.flat_cost(u, response_model);
        if u.iterations.is_empty() {
            return top;
        }
        let sum: f64 = u
            .iterations
            .iter()
            .map(|it| {
                let c = self.flat_cost(&it.usage, it.model.as_deref().or(response_model));
                if it.usage.flagged {
                    c * FLAGGED_USAGE_FACTOR
                } else {
                    c
                }
            })
            .sum();
        sum.max(top)
    }

    /// Computes what to persist for `outcome`; `None` when already settled (exactly once).
    fn prepare(&mut self, outcome: Outcome) -> Option<Option<(f64, Usage)>> {
        if std::mem::replace(&mut self.settled, true) {
            return None;
        }
        let usage = match outcome {
            Outcome::Free => None,
            _ => self.usage(),
        };
        let actual = usage.as_ref().map(|(u, m)| {
            // Flagged iterations are already 6x inside `usage_cost`; a top-level flag
            // multiplies the whole call. Either way the call costs at least its reservation.
            let c = self.usage_cost(u, m.as_deref());
            let c = if u.flagged { c * FLAGGED_USAGE_FACTOR } else { c };
            if u.any_flagged() {
                tracing::warn!(
                    run_id = self.run_id,
                    "llm proxy: usage reports a refused feature; charged {FLAGGED_USAGE_FACTOR}x, at least the reservation"
                );
                c.max(self.reservation)
            } else {
                c
            }
        });
        let cost = match outcome {
            Outcome::Free => None,
            Outcome::Incomplete => Some(actual.unwrap_or(0.0).max(self.reservation)),
            Outcome::Complete => match actual {
                Some(a) => Some(a),
                None if self.status_ok => Some(self.reservation),
                None => None, // an upstream rejection
            },
        };
        Some(cost.map(|c| (round_up(c), usage.map(|(u, _)| u.totals()).unwrap_or_default())))
    }

    /// Settles in the background: for streaming bodies and drops, which outlive the handler.
    fn settle(&mut self, outcome: Outcome) {
        let Some(charge) = self.prepare(outcome) else { return };
        let (meter, db, run_id, reservation) =
            (self.state.meter.clone(), self.state.db.clone(), self.run_id, self.reservation);
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                h.spawn(persist(meter, db, run_id, reservation, charge));
            }
            // The reservation stays in the database and is charged at the next startup.
            Err(_) => tracing::error!(run_id, "llm proxy: no runtime to settle a call on"),
        }
    }

    /// Settles before returning, for responses the proxy itself produces: the reservation is
    /// released in the database before the client sees the reply, so a follow-up request
    /// cannot find it still counted.
    async fn settle_now(&mut self, outcome: Outcome) {
        let Some(charge) = self.prepare(outcome) else { return };
        let (meter, db, run_id, reservation) =
            (self.state.meter.clone(), self.state.db.clone(), self.run_id, self.reservation);
        // `prepare` has already marked this meter settled, so `Drop` will not retry. Run the
        // write on its own task: if the handler future is dropped while we wait (the client
        // disconnected), the release of the reservation still completes.
        let _ = tokio::spawn(persist(meter, db, run_id, reservation, charge)).await;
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

/// Request headers passed to the gateway (`anthropic-beta` after [`filter_betas`]);
/// everything else, the run token included, stays here.
const FORWARDED: [&str; 2] = ["anthropic-version", "content-type"];

/// Response headers passed back to the caller.
fn passed_back(name: &str) -> bool {
    matches!(name, "content-type" | "request-id" | "retry-after" | "x-should-retry") || name.starts_with("anthropic-")
}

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
    // Authentication before the body is read. Failures count against their own per-IP
    // limit (successes do not: one run makes hundreds of calls).
    let auth = match run_token(&headers) {
        Some(_) => match authenticate_run(&state, &headers).await {
            Ok(a) => a,
            Err(e) => return e.into_response(),
        },
        None => None,
    };
    let Some(run) = auth else {
        if let Err(retry) = state.meter.auth_failures.check(&ip) {
            return AppError::rate_limited(retry).into_response();
        }
        return json(StatusCode::UNAUTHORIZED, AUTH_BODY);
    };
    let kind = if metered { SlotKind::Metered } else { SlotKind::Count };
    if kind == SlotKind::Count && state.meter.count_tokens.check(&run.id).is_err() {
        return json(StatusCode::TOO_MANY_REQUESTS, COUNT_RATE_BODY);
    }
    let Some(slot) = state.meter.take_slot(run.id, kind) else {
        return json(StatusCode::TOO_MANY_REQUESTS, CONCURRENCY_BODY);
    };
    let declared =
        headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > MAX_BODY_BYTES as u64) {
        return too_large();
    }
    // Bounded memory: a permit (within the run's share) only while the body is being read.
    let Some(permit) = state.meter.body_permit(run.id).await else {
        return json(StatusCode::SERVICE_UNAVAILABLE, BUSY_BODY);
    };
    let body = match tokio::time::timeout(state.meter.body_deadline, axum::body::to_bytes(body, MAX_BODY_BYTES)).await {
        Ok(Ok(b)) => b,
        Ok(Err(_)) => return too_large(),
        Err(_) => return json(StatusCode::REQUEST_TIMEOUT, BODY_TIMEOUT_BODY),
    };
    drop(permit);

    // Metered: the body is parsed, checked and re-serialised, so the bytes checked are the
    // bytes sent (a duplicate key cannot hide a value from the policy).
    // The parse is bounded: the value count is checked on the raw bytes first, and one parse
    // (with its re-serialisation) runs at a time.
    let (request_model, reserve, forward) = if metered {
        if json_value_count(&body, MAX_JSON_VALUES).is_none() {
            return json(StatusCode::PAYLOAD_TOO_LARGE, TOO_MANY_VALUES_BODY);
        }
        let Ok(_parse_permit) =
            tokio::time::timeout(state.meter.body_wait, state.meter.parse.clone().acquire_owned()).await
        else {
            return json(StatusCode::SERVICE_UNAVAILABLE, BUSY_BODY);
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&body) else {
            return json(StatusCode::BAD_REQUEST, BAD_MODEL_BODY);
        };
        if let Err(field) = request_policy(&parsed) {
            tracing::info!(run_id = run.id, "llm proxy: refused request field {field}");
            return policy_error(&field);
        }
        let (model, max_tokens) = request_params(&parsed);
        let Some(key) = model.as_deref().and_then(|m| resolve_model(m, &proxy.prices)) else {
            return json(StatusCode::BAD_REQUEST, BAD_MODEL_BODY);
        };
        let Ok(forward) = serde_json::to_vec(&parsed) else {
            return json(StatusCode::BAD_REQUEST, BAD_MODEL_BODY);
        };
        let size = body.len().max(forward.len());
        drop(parsed);
        drop(body); // only the re-serialised bytes live on across the upstream wait
        (Some(key.to_string()), round_up(reservation(size, max_tokens, &proxy.prices[key])), Bytes::from(forward))
    } else {
        (None, 0.0, body)
    };
    let headroom = match admit(&state.db, run.id, reserve, state.agent_monthly_cap_usd).await {
        Ok(Admission::Admitted { headroom }) => headroom,
        Ok(Admission::OverBudget) => return json(StatusCode::TOO_MANY_REQUESTS, BUDGET_BODY),
        Ok(Admission::Closed) => return json(StatusCode::UNAUTHORIZED, AUTH_BODY),
        Err(e) => {
            tracing::error!("llm proxy: admission failed: {e}");
            return json(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL_BODY);
        }
    };
    // From here a metered call is reserved; dropping `meter` (the client leaving while we
    // wait for the gateway) settles it as incomplete. A count_tokens slot is held until its
    // response ends.
    let (mut meter, count_slot) = if metered {
        state.meter.pending.fetch_add(1, Ordering::SeqCst);
        let m = Metered {
            state: state.clone(),
            proxy: proxy.clone(),
            run_id: run.id,
            reservation: reserve,
            headroom,
            request_model,
            observer: Observer::None,
            status_ok: false,
            settled: false,
            slot,
        };
        (Some(m), None)
    } else {
        (None, Some(slot))
    };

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
    if let Some(betas) = filter_betas(headers.get_all("anthropic-beta").iter()) {
        req = req.header("anthropic-beta", betas);
    }
    let upstream = match req.body(forward).send().await {
        Ok(r) => r,
        Err(e) => {
            // Free only if the connection was never made (nothing was sent).
            let outcome = if e.is_connect() { Outcome::Free } else { Outcome::Incomplete };
            if let Some(mut m) = meter.take() {
                m.settle_now(outcome).await;
                drop(m); // frees the in-flight slot before the reply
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
        if passed_back(k.as_str()) {
            out = out.header(k, v);
        }
    }
    let stream = futures_util::stream::unfold(Some((upstream, meter, count_slot)), |st| async move {
        let (mut upstream, mut meter, count_slot) = st?;
        match upstream.chunk().await {
            Ok(Some(chunk)) => {
                if let Some(m) = meter.as_mut() {
                    if m.observe(&chunk) {
                        m.settle(Outcome::Incomplete);
                        tracing::warn!(run_id = m.run_id, "llm proxy: stream cut off at the run's cap");
                        return Some((Err(std::io::Error::other("agent run budget reached")), None));
                    }
                }
                Some((Ok::<Bytes, std::io::Error>(chunk), Some((upstream, meter, count_slot))))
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
        Usage {
            input_tokens: i,
            output_tokens: o,
            cache_read_input_tokens: r,
            cache_creation_input_tokens: w,
            ..Default::default()
        }
    }

    fn near(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    /// The Global Constraints table in the `AGENT_PRICES_JSON` format (formerly
    /// `tools/agent/prices.json`, retired with the runner-side proxy).
    const PRICES_JSON: &str = r#"{
  "claude-sonnet-5-5": { "input": 2, "output": 10, "cache_read": 0.10, "cache_write": 2.50 },
  "claude-opus-5-5": { "input": 4, "output": 20, "cache_read": 0.20, "cache_write": 5.00 },
  "claude-haiku-5-5": { "input": 0.10, "output": 0.50, "cache_read": 0.01, "cache_write": 0.125 }
}"#;

    #[test]
    fn default_prices_match_the_global_constraints_table() {
        let file: Prices = serde_json::from_str(PRICES_JSON).unwrap();
        let mut ours = default_prices();
        // The long-context tier is the server's addition (ruling R9).
        ours.get_mut("claude-haiku-5-5").unwrap().long_context = None;
        assert_eq!(ours, file);
    }

    #[test]
    fn costs() {
        let p = default_prices();
        assert!(near(cost_of(&u(1_000_000, 100_000, 0, 0), Some("claude-sonnet-5-5"), &p), 3.0));
        assert!(near(cost_of(&u(0, 0, 1_000_000, 1_000_000), Some("claude-sonnet-5-5"), &p), 2.6));
        assert!(near(cost_of(&u(1_000_000, 0, 0, 0), Some("mystery"), &p), 4.0), "unknown is opus");
        assert!(near(cost_of(&u(1_000_000, 0, 0, 0), None, &p), 4.0));
        assert!(near(cost_of(&u(1_000_000, 0, 0, 0), Some("claude-sonnet-5-5-20261201"), &p), 2.0));
    }

    #[test]
    fn haiku_has_a_long_context_tier_above_100k() {
        let p = default_prices();
        let h = Some("claude-haiku-5-5");
        // At 100K exactly: base rates.
        assert!(near(cost_of(&u(100_000, 1_000, 0, 0), h, &p), (100_000.0 * 0.10 + 1_000.0 * 0.50) / 1e6));
        // Above (input + cache tokens): every rate is the tier's.
        assert!(near(
            cost_of(&u(60_000, 1_000, 30_000, 20_000), h, &p),
            (60_000.0 * 0.5 + 1_000.0 * 2.5 + 30_000.0 * 0.05 + 20_000.0 * 0.625) / 1e6
        ));
        assert!(near(cost_of(&u(1_000_000, 0, 0, 0), Some("claude-haiku-5-5@default"), &p), 0.5));
        // Other models have no tier.
        assert!(near(cost_of(&u(1_000_000, 0, 0, 0), Some("claude-sonnet-5-5"), &p), 2.0));
    }

    #[test]
    fn one_hour_cache_writes_cost_twice_input() {
        let p = default_prices();
        let mut x = u(0, 0, 0, 1_000_000);
        x.cache_write_1h_tokens = 1_000_000;
        assert!(near(cost_of(&x, Some("claude-sonnet-5-5"), &p), 4.0));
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
    fn reservations_have_a_floor() {
        let p = default_prices();
        let body: Value = serde_json::from_str(r#"{"model":"claude-sonnet-5-5","max_tokens":100000}"#).unwrap();
        let (m, max) = request_params(&body);
        assert_eq!((m.as_deref(), max), (Some("claude-sonnet-5-5"), 100000.0));
        let r = reservation(4000, max, &p["claude-sonnet-5-5"]);
        assert!(near(r, (1000.0 * 2.0 + 100_000.0 * 10.0) / 1e6));
        assert_eq!(reservation(40, 1.0, &p["claude-haiku-5-5"]), RESERVATION_FLOOR_USD);
        // A haiku body over 400 KB (100K tokens) reserves at the long-context tier.
        let big = reservation(800_000, 400_000.0, &p["claude-haiku-5-5"]);
        assert!(near(big, (200_000.0 * 0.5 + 400_000.0 * 2.5) / 1e6), "{big}");
        for b in [json!({}), json!({"max_tokens": "9"}), json!({"max_tokens": -1}), json!({"max_tokens": 0}), json!(5)]
        {
            assert_eq!(request_params(&b).1, 32000.0, "{b}");
        }
    }

    #[test]
    fn the_request_policy_names_what_it_refuses() {
        let ok = json!({"model": "m", "max_tokens": 10,
            "system": [{"type": "text", "text": "s", "cache_control": {"type": "ephemeral"}}],
            "tools": [{"name": "Bash", "input_schema": {"type": "object"}}, {"type": "custom", "name": "x"}],
            "messages": [{"role": "user", "content": [
                {"type": "text", "text": "hi", "cache_control": {"type": "ephemeral", "ttl": "5m"}},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AA=="}},
                {"type": "tool_result", "tool_use_id": "t", "content": [{"type": "text", "text": "ok"}]}
            ]}, {"role": "assistant", "content": "plain"}]});
        assert_eq!(request_policy(&ok), Ok(()));
        let cases: [(Value, &str); 12] = [
            (json!({"speed": "fast"}), "speed"),
            (json!({"speed": "standard"}), "speed"),
            (json!({"mcp_servers": []}), "mcp_servers"),
            (
                json!({"tools": [{"type": "web_search_20250305", "name": "web_search"}]}),
                "tools[0].type=web_search_20250305",
            ),
            (json!({"tools": [{"name": "a"}, {"type": "computer_20250124"}]}), "tools[1].type=computer_20250124"),
            (json!({"tools": [{"name": "a", "cache_control": {"ttl": "1h"}}]}), "tools[0].cache_control.ttl=1h"),
            (json!({"cache_control": {"type": "ephemeral", "ttl": "1h"}}), "cache_control"),
            (
                json!({"messages": [{"content": [{"type": "document", "source": {"type": "base64"}}]}]}),
                "messages[0].content[0].type=document",
            ),
            (
                json!({"messages": [{"content": [{"type": "image", "source": {"type": "url", "url": "x"}}]}]}),
                "messages[0].content[0].source.type=url",
            ),
            (
                json!({"messages": [{"content": [{"type": "image", "source": {"type": "file", "file_id": "f"}}]}]}),
                "messages[0].content[0].source.type=file",
            ),
            (
                json!({"messages": [{}, {"content": [{"type": "tool_result", "content": [{"type": "text", "file_id": "f"}]}]}]}),
                "messages[1].content[0].content[0].file_id",
            ),
            (
                json!({"system": [{"type": "text", "text": "s", "cache_control": {"ttl": "1h"}}]}),
                "system[0].cache_control.ttl=1h",
            ),
        ];
        for (body, field) in cases {
            assert_eq!(request_policy(&body), Err(field.to_string()), "{body}");
        }
        let img_file_id =
            json!({"messages": [{"content": [{"type": "image", "source": {"type": "base64", "file_id": "f"}}]}]});
        assert_eq!(request_policy(&img_file_id), Err("messages[0].content[0].source.file_id".into()));
        // Odd values are rendered safely.
        let odd = json!({"tools": [{"type": "x\"}<script>"}]});
        assert_eq!(request_policy(&odd), Err("tools[0].type=xscript".into()));
    }

    #[test]
    fn only_allowlisted_fields_pass() {
        // What Claude Code 2.1.333 sent in the capture.
        let captured = json!({"model": "claude-sonnet-5-5", "max_tokens": 128000, "stream": true,
            "metadata": {"user_id": "u"}, "thinking": {"type": "adaptive", "display": "omitted"},
            "output_config": {"effort": "medium"},
            "context_management": {"edits": [{"type": "clear_thinking_20251015", "keep": "all"}]},
            "system": [{"type": "text", "text": "s"}, {"type": "text", "text": "t", "cache_control": {"type": "ephemeral"}}],
            "tools": [{"name": "Read", "description": "d", "input_schema": {}},
                      {"name": "DeferredToolPlaceholder", "description": "d", "input_schema": {}, "defer_loading": true}],
            "messages": [
                {"role": "user", "content": [{"type": "text", "text": "x"}]},
                {"role": "system", "output_config": {"effort": "medium"}, "content": [{"type": "text", "text": "y"}]},
                {"role": "assistant", "content": [{"type": "tool_use", "id": "t", "name": "Read", "input": {}}]},
                {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t", "content": "ok",
                                              "cache_control": {"type": "ephemeral"}}]}]});
        assert_eq!(request_policy(&captured), Ok(()));
        let cases: [(Value, &str); 10] = [
            (json!({"fallbacks": [{"model": "claude-opus-5"}]}), "fallbacks"),
            (json!({"thread": {"id": "t"}}), "thread"),
            (json!({"service_tier": "priority"}), "service_tier"),
            (json!({"inference_geo": "us"}), "inference_geo"),
            (json!({"compaction": {}}), "compaction"),
            (
                json!({"context_management": {"edits": [{"type": "compact_20260112"}]}}),
                "context_management.edits[0].type=compact_20260112",
            ),
            (
                json!({"context_management": {"edits": [{"type": "clear_tool_uses_20250919"}], "trigger": 1}}),
                "context_management.trigger",
            ),
            (json!({"messages": [{"role": "user", "content": "x", "fallbacks": []}]}), "messages[0].fallbacks"),
            (
                json!({"messages": [{"role": "system", "content": [{"type": "tool_addition", "tool": {}}]}]}),
                "messages[0].content[0].type=tool_addition",
            ),
            (
                json!({"messages": [{"role": "user", "content": [{"type": "tool_reference", "tool_name": "x"}]}]}),
                "messages[0].content[0].type=tool_reference",
            ),
        ];
        for (body, field) in cases {
            assert_eq!(request_policy(&body), Err(field.to_string()), "{body}");
        }
        let cm = json!({"context_management": {"edits": [{"type": "clear_tool_uses_20250919"}, {"type": "clear_thinking_20251015"}]}});
        assert_eq!(request_policy(&cm), Ok(()));
    }

    #[test]
    fn the_value_counter_skips_strings_and_escapes() {
        // `{` weighs 20 and `[` weighs 2 (their allocations); `,` and `:` weigh 1.
        assert_eq!(json_value_count(b"{}", 100), Some(21));
        assert_eq!(json_value_count(b"[]", 100), Some(3));
        assert_eq!(json_value_count(br#"{"a":1,"b":[1,2]}"#, 100), Some(27));
        // Brackets, separators and escaped quotes inside strings do not count.
        assert_eq!(json_value_count(br#"{"a":"[[{,,:}]] \" ,,, [ \\"}"#, 100), Some(22));
        assert_eq!(json_value_count(br#"["\\\"[", "x"]"#, 100), Some(4));
        // An unterminated string swallows the rest.
        assert_eq!(json_value_count(br#"{"a":"[,,,,"#, 100), Some(22));
        // The limit stops the scan.
        let zeros = format!("[{}]", vec!["0"; 1_000_001].join(","));
        assert_eq!(json_value_count(zeros.as_bytes(), 1_000_000), None);
        let fine = format!("[{}]", vec!["0"; 999_998].join(","));
        assert_eq!(json_value_count(fine.as_bytes(), 1_000_000), Some(1_000_000));
    }

    #[test]
    fn object_heavy_bodies_are_weighted_by_their_allocations() {
        // 50,001 single-key objects: about 1.1M weighted units, refused.
        let objects = format!("[{}]", vec![r#"{"":0}"#; 50_001].join(","));
        assert_eq!(json_value_count(objects.as_bytes(), MAX_JSON_VALUES), None);
        // 45,000 of them fit (22 units each).
        let fewer = format!("[{}]", vec![r#"{"":0}"#; 45_000].join(","));
        assert!(json_value_count(fewer.as_bytes(), MAX_JSON_VALUES).is_some());
    }

    /// A Claude Code-sized request: a 200 KB system prompt, 40 tool definitions with nested
    /// schemas and 100 messages of mixed blocks.
    fn realistic_request() -> Value {
        let tools: Vec<Value> = (0..40)
            .map(|i| {
                let props: serde_json::Map<String, Value> = (0..8)
                    .map(|p| {
                        (
                            format!("param_{p}"),
                            json!({"type": "string", "description": "d".repeat(200),
                                                     "enum": ["a", "b", "c"]}),
                        )
                    })
                    .collect();
                json!({"name": format!("Tool{i}"), "description": "x".repeat(2000), "input_schema": {
                    "type": "object", "properties": props, "required": ["param_0", "param_1"],
                    "additionalProperties": false, "$schema": "http://json-schema.org/draft-07/schema#"}})
            })
            .collect();
        let messages: Vec<Value> = (0..100)
            .map(|i| match i % 4 {
                0 => json!({"role": "user", "content": [{"type": "text", "text": "q".repeat(3000)}]}),
                1 => json!({"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "", "signature": "s".repeat(400)},
                    {"type": "text", "text": "a".repeat(500)},
                    {"type": "tool_use", "id": format!("toolu_{i}"), "name": "Read",
                     "input": {"file_path": "/repo/src/main.rs", "offset": 1, "limit": 2000}}]}),
                2 => json!({"role": "user", "content": [{"type": "tool_result", "tool_use_id": format!("toolu_{}", i - 1),
                    "content": [{"type": "text", "text": "r".repeat(8000)}], "cache_control": {"type": "ephemeral"}}]}),
                _ => json!({"role": "system", "output_config": {"effort": "medium"},
                    "content": [{"type": "text", "text": "y".repeat(300), "cache_control": {"type": "ephemeral"}}]}),
            })
            .collect();
        json!({"model": "claude-sonnet-5-5", "max_tokens": 128000, "stream": true,
               "thinking": {"type": "adaptive", "display": "omitted"},
               "context_management": {"edits": [{"type": "clear_thinking_20251015", "keep": "all"}]},
               "output_config": {"effort": "medium"}, "metadata": {"user_id": "u"},
               "system": [{"type": "text", "text": "S".repeat(200_000), "cache_control": {"type": "ephemeral"}}],
               "tools": tools, "messages": messages})
    }

    #[test]
    fn a_realistic_claude_code_request_is_well_under_the_value_limit() {
        let req = realistic_request();
        assert_eq!(request_policy(&req), Ok(()));
        let body = serde_json::to_vec(&req).unwrap();
        assert!(body.len() > 200_000);
        let n = json_value_count(&body, MAX_JSON_VALUES).unwrap();
        assert!(n < MAX_JSON_VALUES / 20, "{n} weighted units");
    }

    #[test]
    fn a_flagged_iteration_flags_the_call_for_the_floor() {
        let (u, _) = usage_from_json(
            br#"{"usage":{"iterations":[{"type":"compaction","input_tokens":5},{"type":"message","input_tokens":1}]}}"#,
        )
        .unwrap();
        assert!(u.any_flagged() && !u.flagged);
        let (u, _) = usage_from_json(
            br#"{"usage":{"iterations":[{"type":"message","input_tokens":1,
            "server_tool_use":{"web_search_requests":1}}]}}"#,
        )
        .unwrap();
        assert!(u.any_flagged(), "a server tool inside an iteration");
        let (u, _) = usage_from_json(br#"{"usage":{"iterations":[{"type":"message","input_tokens":1}]}}"#).unwrap();
        assert!(!u.any_flagged());
    }

    #[test]
    fn non_message_iterations_are_flagged() {
        let (u, _) = usage_from_json(
            br#"{"usage":{"iterations":[{"type":"compaction","input_tokens":5},{"type":"message","input_tokens":1}]}}"#,
        )
        .unwrap();
        assert!(u.iterations[0].usage.flagged && !u.iterations[1].usage.flagged);
        assert!(!u.flagged, "the call itself is not flagged; the iteration is");
    }

    #[test]
    fn only_allowlisted_betas_are_forwarded() {
        let hv = |s: &'static str| HeaderValue::from_static(s);
        let kept = filter_betas(
            [
                hv("claude-code-20250219, compact-2026-01-12,server-side-fallback-2026-06-01"),
                hv("inline-tools-2026-09-15,effort-2025-11-24, message-threads-2026-01-01, claude-code-20250219"),
            ]
            .iter(),
        );
        assert_eq!(kept.unwrap(), "claude-code-20250219,effort-2025-11-24");
        let all = ALLOWED_BETAS.join(",");
        assert_eq!(filter_betas([HeaderValue::from_str(&all).unwrap()].iter()).unwrap(), all.as_str());
        assert_eq!(filter_betas([hv("prompt-caching-2024-07-31")].iter()), None);
    }

    #[test]
    fn iterations_are_read_from_json_and_sse() {
        let body = br#"{"model":"claude-sonnet-5-5","usage":{"input_tokens":10,"output_tokens":5,
            "iterations":[{"type":"compaction","input_tokens":900000,"output_tokens":3000,"model":"claude-haiku-5-5"},
                          {"type":"message","input_tokens":10,"output_tokens":5}]}}"#;
        let (u, _) = usage_from_json(body).unwrap();
        assert_eq!(u.iterations.len(), 2);
        assert_eq!(u.iterations[0].model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!((u.iterations[0].usage.input_tokens, u.iterations[1].usage.output_tokens), (900_000, 5));
        let t = u.totals();
        assert_eq!((t.input_tokens, t.output_tokens), (900_010, 3005));
        // An empty array (as Claude Code's own result shows) means none.
        let (u, _) = usage_from_json(br#"{"usage":{"input_tokens":1,"iterations":[]}}"#).unwrap();
        assert!(u.iterations.is_empty());
        // In SSE they arrive in message_delta.
        let sse = SSE.replace(
            r#""usage":{"output_tokens":54}"#,
            r#""usage":{"output_tokens":54,"iterations":[{"type":"compaction","input_tokens":7},{"type":"message","input_tokens":3}]}"#,
        );
        let u = usage_from_sse(sse.as_bytes()).unwrap();
        assert_eq!(u.totals().input_tokens, 10);
    }

    #[test]
    fn denied_feature_betas_are_not_forwarded() {
        let hv = |s: &'static str| HeaderValue::from_static(s);
        let kept = filter_betas(
            [
                hv("claude-code-20250219, context-1m-2025-08-07"),
                hv("interleaved-thinking-2025-05-14,MCP-client-2025-04-04"),
            ]
            .iter(),
        );
        assert_eq!(kept.unwrap(), "claude-code-20250219,interleaved-thinking-2025-05-14");
        for denied in [
            "context-1m-2025-08-07",
            "mcp-client-2025-11-20",
            "advisor-tool-2026-03-01",
            "files-api-2025-04-14",
            "fast-mode-2026-02-01",
            "computer-use-2025-01-24",
            "code-execution-2025-08-25",
        ] {
            assert_eq!(filter_betas([HeaderValue::from_static(denied)].iter()), None, "{denied}");
        }
        assert_eq!(filter_betas(std::iter::empty()), None);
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
    fn usage_flags_refused_features_and_reads_one_hour_writes() {
        let fast = SSE.replace(r#""speed":"standard""#, r#""speed":"fast""#);
        assert!(usage_from_sse(fast.as_bytes()).unwrap().flagged);
        assert!(!usage_from_sse(SSE.as_bytes()).unwrap().flagged);
        let (x, _) =
            usage_from_json(br#"{"usage":{"input_tokens":1,"server_tool_use":{"web_search_requests":2}}}"#).unwrap();
        assert!(x.flagged);
        let (x, _) =
            usage_from_json(br#"{"usage":{"input_tokens":1,"server_tool_use":{"web_search_requests":0}}}"#).unwrap();
        assert!(!x.flagged);
        let (x, _) = usage_from_json(
            br#"{"usage":{"cache_creation_input_tokens":30,"cache_creation":{"ephemeral_1h_input_tokens":20}}}"#,
        )
        .unwrap();
        assert_eq!((x.cache_creation_input_tokens, x.cache_write_1h_tokens), (30, 20));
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
        let ok = PRICES_JSON;
        let parsed = parse_prices(ok).unwrap();
        assert_eq!(parsed["claude-sonnet-5-5"], default_prices()["claude-sonnet-5-5"]);
        let missing = r#"{"claude-sonnet-5-5":{"input":2,"output":10,"cache_read":0.1,"cache_write":2.5}}"#;
        assert!(parse_prices(missing).unwrap_err().contains("claude-opus-5-5"));
        let negative = ok.replace(r#""input": 4,"#, r#""input": -4,"#);
        assert!(parse_prices(&negative).is_err());
        assert!(parse_prices("[]").is_err());
        assert!(parse_prices(&ok.replace("cache_write", "cache_writes")).is_err());
        let tier = ok.replace(
            r#""cache_write": 0.125 }"#,
            r#""cache_write": 0.125, "long_context": {"above_tokens": 100000, "input": 0.5, "output": 2.5, "cache_read": 0.05, "cache_write": 0.625} }"#,
        );
        assert_eq!(parse_prices(&tier).unwrap(), default_prices());
        assert!(parse_prices(&tier.replace(r#""output": 2.5"#, r#""output": -2.5"#)).is_err());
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
