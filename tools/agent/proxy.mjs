#!/usr/bin/env node
// Local budget proxy for the model gateway (Node built-ins only).
// Holds the real API key, counts cost per response, refuses requests once the cap is reached.
import http from 'node:http';
import https from 'node:https';
import fs from 'node:fs';
import { pathToFileURL } from 'node:url';

const USAGE_KEYS = ['input_tokens', 'output_tokens', 'cache_read_input_tokens', 'cache_creation_input_tokens'];
const FALLBACK_MODEL = 'claude-opus-5-5';
const DROP_REQ = new Set([
  'host', 'authorization', 'x-api-key', 'content-length', 'connection', 'keep-alive',
  'proxy-connection', 'proxy-authorization', 'te', 'trailer', 'upgrade', 'transfer-encoding', 'accept-encoding',
]);
const DROP_RES = new Set(['connection', 'keep-alive', 'proxy-connection', 'upgrade']);

export function resolveModel(id, prices) {
  if (typeof id !== 'string' || !id) return undefined;
  if (Object.hasOwn(prices, id)) return id;
  const stripped = id.replace(/@.*$/, '').replace(/-\d{8}$/, '');
  if (Object.hasOwn(prices, stripped)) return stripped;
  let best;
  for (const k of Object.keys(prices)) {
    if (stripped.startsWith(k) && (!best || k.length > best.length)) best = k;
  }
  return best;
}

export function validatePrices(prices) {
  for (const m of ['claude-sonnet-5-5', 'claude-opus-5-5', 'claude-haiku-5-5']) {
    const p = prices?.[m];
    if (!p) throw new Error(`prices missing entry for ${m}`);
    for (const f of ['input', 'output', 'cache_read', 'cache_write']) {
      if (!Number.isFinite(p[f]) || p[f] < 0) throw new Error(`prices.${m}.${f} must be a non-negative number`);
    }
  }
}

export function costOf(usage, model, prices) {
  const p = prices[resolveModel(model, prices) || FALLBACK_MODEL];
  const u = usage || {};
  const n = (k) => (Number.isFinite(u[k]) ? u[k] : 0);
  return (
    (n('input_tokens') * p.input +
      n('output_tokens') * p.output +
      n('cache_read_input_tokens') * p.cache_read +
      n('cache_creation_input_tokens') * p.cache_write) / 1e6
  );
}

function pickUsage(src) {
  const out = {};
  if (src && typeof src === 'object') {
    for (const k of USAGE_KEYS) if (Number.isFinite(src[k])) out[k] = src[k];
  }
  return out;
}

// Incremental SSE parser: keeps only usage/model, never the whole stream.
class SseUsageParser {
  constructor() {
    this.buf = '';
    this.start = {};
    this.delta = {};
    this.model = undefined;
    this.seen = false;
  }
  push(text) {
    this.buf += text;
    let i;
    while ((i = this.buf.indexOf('\n')) >= 0) {
      this.line(this.buf.slice(0, i));
      this.buf = this.buf.slice(i + 1);
    }
  }
  line(raw) {
    const line = raw.endsWith('\r') ? raw.slice(0, -1) : raw;
    if (!line.startsWith('data:') || !line.includes('usage')) return;
    let ev;
    try { ev = JSON.parse(line.slice(5).trim()); } catch { return; }
    if (ev?.type === 'message_start' && ev.message) {
      this.start = pickUsage(ev.message.usage);
      if (typeof ev.message.model === 'string') this.model = ev.message.model;
      this.seen = true;
    } else if (ev?.type === 'message_delta' && ev.usage) {
      this.delta = pickUsage(ev.usage); // last delta wins
      this.seen = true;
    }
  }
  result() {
    if (this.buf) { this.line(this.buf); this.buf = ''; }
    const m = { ...this.start, ...this.delta };
    const out = {};
    for (const k of USAGE_KEYS) out[k] = m[k] || 0;
    return out;
  }
}

export function usageFromSse(text) {
  const p = new SseUsageParser();
  p.push(text);
  return p.result();
}

function usageFromJson(text) {
  let j;
  try { j = JSON.parse(text); } catch { return null; }
  if (!j || typeof j !== 'object' || !j.usage || typeof j.usage !== 'object') return null;
  const m = pickUsage(j.usage);
  const usage = {};
  for (const k of USAGE_KEYS) usage[k] = m[k] || 0;
  return { usage, model: typeof j.model === 'string' ? j.model : undefined };
}

function emptyTokens() {
  return { input_tokens: 0, output_tokens: 0, cache_read_input_tokens: 0, cache_creation_input_tokens: 0 };
}

const ROUTE_MESSAGES = '/v1/messages';
const ROUTE_COUNT = '/v1/messages/count_tokens';
const DEFAULT_MAX_TOKENS = 32000;
const MAX_BODY_BYTES = 32 * 1024 * 1024;
const BUDGET_BODY = '{"type":"error","error":{"type":"rate_limit_error","message":"agent run budget reached"}}';

export function createProxy({ upstream, apiKey, capUsd, prices, onUsage }) {
  validatePrices(prices);
  const base = new URL(upstream);
  const transport = base.protocol === 'https:' ? https : http;
  const basePath = base.pathname.replace(/\/+$/, '');
  const state = { model_costs: {}, total_usd: 0, tokens: emptyTokens(), requests: 0, capped: false };
  let reserved = 0; // worst-case cost of in-flight metered requests

  const snapshot = () => ({
    model_costs: { ...state.model_costs },
    total_usd: state.total_usd,
    tokens: { ...state.tokens },
    requests: state.requests,
    capped: state.capped,
  });

  function reply(res, status, body) {
    if (res.headersSent) { res.destroy(); return; }
    res.writeHead(status, { 'content-type': 'application/json' });
    res.end(body);
  }

  // A metered request settles exactly once (see settleOnce). It is free ONLY for a
  // connect-phase failure, before any bytes of the request were written upstream
  // (mode 'free'). Every other incomplete outcome (client abort, upstream reset, timeout,
  // paused stream closed early) is charged max(actual, reservation): the gateway may
  // already have billed for output we never saw.
  //   'free'       release the reservation, charge nothing
  //   'incomplete' charge max(actual cost, reservation)
  //   'complete'   charge actual cost; with no usage, charge the reservation only for 2xx
  function settle(usage, modelKey, reservation, mode) {
    reserved = Math.max(0, reserved - reservation);
    if (mode === 'free') return;
    const actual = usage ? costOf(usage, modelKey, prices) : 0;
    let cost;
    if (mode === 'incomplete') cost = Math.max(actual, reservation);
    else cost = usage ? actual : reservation;
    if (usage) for (const k of USAGE_KEYS) state.tokens[k] += usage[k] || 0;
    state.model_costs[modelKey] = (state.model_costs[modelKey] || 0) + cost;
    state.total_usd += cost;
    state.requests += 1;
    state.capped = state.total_usd >= capUsd;
    if (onUsage) {
      try { onUsage(snapshot()); } catch { /* never break proxying over a summary failure */ }
    }
  }

  const server = http.createServer((req, res) => {
    const target = req.url || '';
    // Strict allowlist on the raw target: origin-form only, exact paths, no normalisation.
    const q = target.indexOf('?');
    const pathname = q >= 0 ? target.slice(0, q) : target;
    const query = q >= 0 ? target.slice(q) : '';
    if (pathname !== ROUTE_MESSAGES && pathname !== ROUTE_COUNT) {
      req.resume();
      reply(res, 404, '{"type":"error","error":{"type":"not_found_error","message":"not found"}}');
      return;
    }
    const metered = pathname === ROUTE_MESSAGES;
    const chunks = [];
    let size = 0;
    let tooBig = false;
    let drainTimer;
    req.on('data', (c) => {
      size += c.length;
      if (tooBig) {
        // Hard stop for a client that keeps sending.
        if (size > MAX_BODY_BYTES * 4) req.destroy();
        return;
      }
      if (size > MAX_BODY_BYTES) {
        tooBig = true;
        chunks.length = 0;
        drainTimer = setTimeout(() => req.destroy(), 5000);
        return; // keep discarding; the 413 is sent on 'end' (lingering close, RFC 9112 9.6)
      }
      chunks.push(c);
    });
    req.on('error', () => { try { res.destroy(); } catch { /* ignore */ } });
    req.on('close', () => clearTimeout(drainTimer));
    req.on('end', () => {
      if (tooBig) {
        clearTimeout(drainTimer);
        res.setHeader('connection', 'close');
        reply(res, 413, '{"type":"error","error":{"type":"request_too_large","message":"request body too large"}}');
        return;
      }
      const body = Buffer.concat(chunks);
      let reqModel;
      let maxTokens = DEFAULT_MAX_TOKENS;
      if (metered) {
        try {
          const j = JSON.parse(body.toString('utf8'));
          if (typeof j.model === 'string') reqModel = j.model;
          if (typeof j.max_tokens === 'number' && Number.isFinite(j.max_tokens) && j.max_tokens > 0) maxTokens = j.max_tokens;
        } catch { /* defaults */ }
      }
      const reqKey = resolveModel(reqModel, prices) || FALLBACK_MODEL;
      const p = prices[reqKey];
      const reservation = metered ? ((body.length / 4) * p.input + maxTokens * p.output) / 1e6 : 0;

      if (state.total_usd + reserved + reservation > capUsd || state.total_usd >= capUsd) {
        state.capped = true;
        reply(res, 429, BUDGET_BODY);
        return;
      }
      reserved += reservation;
      let released = false;
      const settleOnce = (usage, modelKey, mode) => {
        if (released) return;
        released = true;
        settle(usage, modelKey, reservation, mode);
      };
      try {
        forward(req, res, body, { pathname, query, metered, reqKey, settleOnce });
      } catch {
        settleOnce(null, reqKey, 'free'); // nothing was sent upstream
        reply(res, 502, '{"type":"error","error":{"type":"api_error","message":"proxy forward failed"}}');
      }
    });
  });

  function forward(req, res, body, { pathname, query, metered, reqKey, settleOnce }) {
    const headers = {};
    for (const [k, v] of Object.entries(req.headers)) if (!DROP_REQ.has(k)) headers[k] = v;
    headers.host = base.host;
    headers.authorization = `Bearer ${apiKey}`;
    headers['accept-encoding'] = 'identity';
    headers['content-length'] = String(body.length);
    if (!String(headers['user-agent'] || '').startsWith('claude-cli/')) headers['user-agent'] = 'claude-cli/agent-proxy';

    const up = transport.request({
      protocol: base.protocol,
      hostname: base.hostname,
      port: base.port || undefined,
      method: req.method,
      path: basePath + pathname + query,
      headers,
    }, (ures) => {
      const isSse = String(ures.headers['content-type'] || '').includes('text/event-stream');
      const sse = new SseUsageParser();
      const jsonChunks = [];
      const outHeaders = {};
      for (const [k, v] of Object.entries(ures.headers)) if (!DROP_RES.has(k)) outHeaders[k] = v;
      res.writeHead(ures.statusCode, outHeaders);

      const decoder = new TextDecoder();
      let done = false;
      const finish = (complete) => {
        if (done) return;
        done = true;
        if (!metered) return;
        const ok = ures.statusCode >= 200 && ures.statusCode < 300;
        let usage = null;
        let respModel;
        try {
          if (isSse) {
            sse.push(decoder.decode());
            if (sse.seen) { usage = sse.result(); respModel = sse.model; }
          } else {
            const parsed = usageFromJson(Buffer.concat(jsonChunks).toString('utf8'));
            if (parsed) { usage = parsed.usage; respModel = parsed.model; }
          }
        } catch { usage = null; }
        const key = resolveModel(respModel, prices) || reqKey;
        // Incomplete: max(actual, reservation). Complete 2xx without usage: reservation.
        // A complete non-2xx without usage is an upstream rejection and costs nothing.
        settleOnce(usage, key, complete ? (ok || usage ? 'complete' : 'free') : 'incomplete');
      };

      ures.on('data', (chunk) => {
        if (metered) {
          if (isSse) sse.push(decoder.decode(chunk, { stream: true }));
          else jsonChunks.push(chunk);
        }
        if (!res.write(chunk)) {
          ures.pause();
          res.once('drain', () => ures.resume());
        }
      });
      ures.on('end', () => { finish(true); res.end(); });
      ures.on('error', () => { finish(false); res.destroy(); });
      ures.on('aborted', () => { finish(false); res.destroy(); });
      res.on('close', () => { finish(false); ures.destroy(); }); // no-op if already settled
    });

    up.on('error', (err) => {
      // Free only if the connection was never established. Any later error (reset,
      // hang up after the client aborted, timeout) may still have been billed.
      const connectFailure = ['ECONNREFUSED', 'ENOTFOUND', 'EAI_AGAIN'].includes(err?.code) && !clientAborted;
      settleOnce(null, reqKey, connectFailure ? 'free' : 'incomplete');
      reply(res, 502, '{"type":"error","error":{"type":"api_error","message":"upstream connection failed"}}');
    });
    let clientAborted = false;
    res.on('close', () => { if (!res.writableFinished) { clientAborted = true; up.destroy(); } });
    up.end(body);
  }

  server.getSummary = snapshot;
  return server;
}

function writeSummaryAtomic(file, summary) {
  const tmp = `${file}.${process.pid}.tmp`;
  fs.writeFileSync(tmp, JSON.stringify(summary));
  fs.renameSync(tmp, file);
}

function parseArgs(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) {
    if (argv[i].startsWith('--')) out[argv[i].slice(2)] = argv[++i];
  }
  return out;
}

function main() {
  const a = parseArgs(process.argv.slice(2));
  const apiKey = (process.env.FUELIX_API_KEY || '').trim();
  if (!apiKey) { console.error('FUELIX_API_KEY is not set'); process.exit(2); }
  if (/[\x00-\x1f\x7f]/.test(apiKey)) { console.error('FUELIX_API_KEY contains control characters'); process.exit(2); }
  const capUsd = Number(a['cap-usd']);
  if (!a.upstream || !a.prices || !a.summary || !Number.isFinite(capUsd)) {
    console.error('usage: proxy.mjs --port <p> --upstream <url> --cap-usd <n> --prices <file> --summary <file>');
    process.exit(2);
  }
  const summaryFile = a.summary;
  let server;
  try {
    const prices = JSON.parse(fs.readFileSync(a.prices, 'utf8'));
    server = createProxy({
      upstream: a.upstream, apiKey, capUsd, prices,
      onUsage: (s) => writeSummaryAtomic(summaryFile, s),
    });
  } catch (e) {
    console.error(`startup failed: ${String(e?.message || e).split(apiKey).join('[redacted]')}`);
    process.exit(2);
  }
  const shutdown = () => {
    try { writeSummaryAtomic(summaryFile, server.getSummary()); } catch { /* ignore */ }
    process.exit(0);
  };
  process.on('SIGTERM', shutdown);
  process.on('SIGINT', shutdown);
  server.listen(Number(a.port || 0), '127.0.0.1', () => {
    writeSummaryAtomic(summaryFile, server.getSummary());
    console.log(`listening ${server.address().port}`);
  });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main();
