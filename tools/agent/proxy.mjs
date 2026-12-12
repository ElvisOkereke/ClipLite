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

export function costOf(usage, model, prices) {
  const p = prices[model] || prices[FALLBACK_MODEL];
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

export function createProxy({ upstream, apiKey, capUsd, prices, onUsage }) {
  const base = new URL(upstream);
  const transport = base.protocol === 'https:' ? https : http;
  const basePath = base.pathname.replace(/\/+$/, '');
  const state = { model_costs: {}, total_usd: 0, tokens: emptyTokens(), requests: 0, capped: false };

  const snapshot = () => ({
    model_costs: { ...state.model_costs },
    total_usd: state.total_usd,
    tokens: { ...state.tokens },
    requests: state.requests,
    capped: state.capped,
  });

  function record(usage, model) {
    const cost = costOf(usage, model, prices);
    const key = prices[model] ? model : FALLBACK_MODEL;
    state.model_costs[key] = (state.model_costs[key] || 0) + cost;
    state.total_usd += cost;
    for (const k of USAGE_KEYS) state.tokens[k] += usage[k] || 0;
    state.requests += 1;
    state.capped = state.total_usd >= capUsd;
    if (onUsage) {
      try { onUsage(snapshot()); } catch { /* never break proxying over a summary failure */ }
    }
  }

  const server = http.createServer((req, res) => {
    if (state.total_usd >= capUsd) {
      state.capped = true;
      req.resume();
      res.writeHead(429, { 'content-type': 'application/json' });
      res.end('{"type":"error","error":{"type":"rate_limit_error","message":"agent run budget reached"}}');
      return;
    }
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('error', () => { try { res.destroy(); } catch { /* ignore */ } });
    req.on('end', () => forward(req, res, Buffer.concat(chunks)));
  });

  function forward(req, res, body) {
    const pathname = (req.url || '/').split('?')[0];
    const counted = pathname === '/v1/messages';
    let reqModel;
    if (counted) {
      try { const m = JSON.parse(body.toString('utf8')).model; if (typeof m === 'string') reqModel = m; } catch { /* ignore */ }
    }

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
      path: basePath + req.url,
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
      const finish = () => {
        if (done) return;
        done = true;
        if (!counted) return;
        let usage; let model = reqModel;
        if (isSse) {
          sse.push(decoder.decode());
          if (!sse.seen) return;
          usage = sse.result();
          model = sse.model || model;
        } else {
          const parsed = usageFromJson(Buffer.concat(jsonChunks).toString('utf8'));
          if (!parsed) return;
          usage = parsed.usage;
          model = parsed.model || model;
        }
        record(usage, model);
      };

      ures.on('data', (chunk) => {
        if (counted) {
          if (isSse) sse.push(decoder.decode(chunk, { stream: true }));
          else jsonChunks.push(chunk);
        }
        if (!res.write(chunk)) {
          ures.pause();
          res.once('drain', () => ures.resume());
        }
      });
      ures.on('end', () => { finish(); res.end(); });
      ures.on('error', () => { finish(); res.destroy(); });
      ures.on('aborted', () => { finish(); res.destroy(); });
      res.on('close', () => { if (!ures.complete) { finish(); ures.destroy(); } });
    });

    up.on('error', () => {
      if (res.headersSent) { res.destroy(); return; }
      res.writeHead(502, { 'content-type': 'application/json' });
      res.end('{"type":"error","error":{"type":"api_error","message":"upstream connection failed"}}');
    });
    res.on('close', () => { if (!res.writableFinished) up.destroy(); });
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
  const apiKey = process.env.FUELIX_API_KEY;
  if (!apiKey) { console.error('FUELIX_API_KEY is not set'); process.exit(2); }
  const capUsd = Number(a['cap-usd']);
  if (!a.upstream || !a.prices || !a.summary || !Number.isFinite(capUsd)) {
    console.error('usage: proxy.mjs --port <p> --upstream <url> --cap-usd <n> --prices <file> --summary <file>');
    process.exit(2);
  }
  const prices = JSON.parse(fs.readFileSync(a.prices, 'utf8'));
  const summaryFile = a.summary;
  const server = createProxy({
    upstream: a.upstream, apiKey, capUsd, prices,
    onUsage: (s) => writeSummaryAtomic(summaryFile, s),
  });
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
