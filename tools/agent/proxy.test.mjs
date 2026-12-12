import { test } from 'node:test';
import assert from 'node:assert/strict';
import http from 'node:http';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawn } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { costOf, usageFromSse, createProxy, resolveModel } from './proxy.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const prices = JSON.parse(fs.readFileSync(path.join(here, 'prices.json'), 'utf8'));
const REAL_KEY = 'sk-real-gateway-key-9f8e7d6c';

const SSE = [
  'event: message_start',
  'data: {"type":"message_start","message":{"id":"msg_1","type":"message","role":"assistant","model":"claude-sonnet-5-5","content":[],"usage":{"input_tokens":378,"output_tokens":1,"cache_creation_input_tokens":10,"cache_read_input_tokens":20,"cache_creation":{"ephemeral_5m_input_tokens":10},"speed":"standard"}}}',
  '',
  'event: content_block_delta',
  'data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hi"}}',
  '',
  'event: message_delta',
  'data: {"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":54}}',
  '',
  'event: message_stop',
  'data: {"type":"message_stop"}',
  '',
  '',
].join('\n');

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

test('costOf sonnet 1M in + 100k out = 3.0', () => {
  const c = costOf({ input_tokens: 1_000_000, output_tokens: 100_000 }, 'claude-sonnet-5-5', prices);
  assert.ok(Math.abs(c - 3.0) < 1e-9);
});

test('costOf includes cache tokens', () => {
  const c = costOf({ cache_read_input_tokens: 1_000_000, cache_creation_input_tokens: 1_000_000 }, 'claude-sonnet-5-5', prices);
  assert.ok(Math.abs(c - 2.6) < 1e-9);
});

test('costOf unknown model uses opus', () => {
  const c = costOf({ input_tokens: 1_000_000 }, 'mystery', prices);
  assert.ok(Math.abs(c - 4) < 1e-9);
});

test('usageFromSse merges start with last delta', () => {
  assert.deepEqual(usageFromSse(SSE), {
    input_tokens: 378,
    output_tokens: 54,
    cache_read_input_tokens: 20,
    cache_creation_input_tokens: 10,
  });
});

test('usageFromSse: delta input fields override', () => {
  const t = SSE.replace('"usage":{"output_tokens":54}', '"usage":{"input_tokens":400,"output_tokens":54,"cache_read_input_tokens":0}');
  const u = usageFromSse(t);
  assert.equal(u.input_tokens, 400);
  assert.equal(u.cache_read_input_tokens, 0);
  assert.equal(u.cache_creation_input_tokens, 10);
});

test('usageFromSse tolerates CRLF and garbage', () => {
  const u = usageFromSse(SSE.replace(/\n/g, '\r\n') + 'data: {not json\n');
  assert.equal(u.output_tokens, 54);
});

function listen(server) {
  return new Promise((r) => server.listen(0, '127.0.0.1', () => r(server.address().port)));
}

function request(port, { method = 'POST', url = '/v1/messages', headers = {}, body = '{}' } = {}) {
  return new Promise((resolve, reject) => {
    const req = http.request({ host: '127.0.0.1', port, method, path: url, headers }, (res) => {
      const chunks = [];
      res.on('data', (c) => chunks.push(c));
      const done = () => resolve({ status: res.statusCode, headers: res.headers, body: Buffer.concat(chunks).toString() });
      res.on('end', done);
      res.on('close', done);
    });
    req.on('error', reject);
    req.end(body);
  });
}

async function setup({ capUsd, handler }) {
  const seen = [];
  const upstream = http.createServer((req, res) => {
    const chunks = [];
    req.on('data', (c) => chunks.push(c));
    req.on('end', () => {
      seen.push({ method: req.method, url: req.url, headers: req.headers, body: Buffer.concat(chunks).toString() });
      handler(req, res);
    });
  });
  const upPort = await listen(upstream);
  const usages = [];
  const proxy = createProxy({
    upstream: `http://127.0.0.1:${upPort}`,
    apiKey: REAL_KEY,
    capUsd,
    prices,
    onUsage: (s) => usages.push(s),
  });
  const port = await listen(proxy);
  const close = () => {
    proxy.closeAllConnections?.();
    upstream.closeAllConnections?.();
    proxy.close();
    upstream.close();
  };
  return { seen, port, usages, close };
}

const sseHandler = (req, res) => {
  res.writeHead(200, { 'content-type': 'text/event-stream' });
  res.write(SSE.slice(0, 50));
  setTimeout(() => res.end(SSE.slice(50)), 10);
};

test('proxy swaps auth, forwards path/query, streams, counts', async () => {
  const t = await setup({ capUsd: 100, handler: sseHandler });
  try {
    const r = await request(t.port, {
      url: '/v1/messages?beta=true',
      headers: {
        authorization: 'Bearer dummy-incoming-token',
        'x-api-key': 'dummy-x-api-key',
        'user-agent': 'curl/8',
        'anthropic-version': '2023-06-01',
        'anthropic-beta': 'foo',
        'content-type': 'application/json',
      },
      body: '{"model":"claude-sonnet-5-5","stream":true}',
    });
    assert.equal(r.status, 200);
    assert.equal(r.body, SSE);
    const s = t.seen[0];
    assert.equal(s.url, '/v1/messages?beta=true');
    assert.equal(s.headers.authorization, `Bearer ${REAL_KEY}`);
    assert.equal(s.headers['x-api-key'], undefined);
    assert.ok(s.headers['user-agent'].startsWith('claude-cli/'));
    assert.equal(s.headers['anthropic-version'], '2023-06-01');
    assert.equal(s.headers['anthropic-beta'], 'foo');
    assert.ok(!JSON.stringify(s.headers).includes('dummy'));
    assert.ok(s.headers.host.startsWith('127.0.0.1:'));
    assert.equal(s.body, '{"model":"claude-sonnet-5-5","stream":true}');
    await sleep(50);
    assert.equal(t.usages.length, 1);
    assert.equal(t.usages[0].requests, 1);
    assert.equal(t.usages[0].tokens.output_tokens, 54);
  } finally { t.close(); }
});

test('claude-cli user agent is preserved', async () => {
  const t = await setup({ capUsd: 100, handler: sseHandler });
  try {
    await request(t.port, { headers: { 'user-agent': 'claude-cli/2.1.0 (external)' } });
    assert.equal(t.seen[0].headers['user-agent'], 'claude-cli/2.1.0 (external)');
  } finally { t.close(); }
});

test('cap reached -> 429 without contacting upstream; summary capped', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'proxy-'));
  const summary = path.join(dir, 'summary.json');
  const bigUsage = JSON.stringify({ id: 'm', model: 'claude-opus-5-5', usage: { input_tokens: 1_000_000, output_tokens: 0 } });
  const seen = [];
  const upstream = http.createServer((req, res) => {
    seen.push(req.url);
    res.writeHead(200, { 'content-type': 'application/json' });
    res.end(bigUsage);
  });
  const upPort = await listen(upstream);
  const proxy = createProxy({
    upstream: `http://127.0.0.1:${upPort}`, apiKey: REAL_KEY, capUsd: 1, prices,
    onUsage: (s) => fs.writeFileSync(summary, JSON.stringify(s)),
  });
  const port = await listen(proxy);
  try {
    const r1 = await request(port);
    assert.equal(r1.status, 200);
    assert.equal(r1.body, bigUsage);
    await sleep(30);
    const r2 = await request(port);
    assert.equal(r2.status, 429);
    assert.deepEqual(JSON.parse(r2.body), { type: 'error', error: { type: 'rate_limit_error', message: 'agent run budget reached' } });
    assert.equal(seen.length, 1);
    const s = JSON.parse(fs.readFileSync(summary, 'utf8'));
    assert.equal(s.capped, true);
    assert.equal(s.total_usd, 4);
    assert.equal(s.model_costs['claude-opus-5-5'], 4);
  } finally {
    proxy.closeAllConnections?.(); upstream.closeAllConnections?.(); proxy.close(); upstream.close();
  }
});

test('count_tokens is forwarded but not counted', async () => {
  const t = await setup({ capUsd: 100, handler: (q, res) => { res.writeHead(200, { 'content-type': 'application/json' }); res.end('{"input_tokens":5000000}'); } });
  try {
    const r = await request(t.port, { url: '/v1/messages/count_tokens' });
    assert.equal(r.status, 200);
    await sleep(30);
    assert.equal(t.usages.length, 0);
  } finally { t.close(); }
});

test('non-2xx passes through and usage counted if present', async () => {
  const t = await setup({ capUsd: 100, handler: (q, res) => { res.writeHead(529, { 'content-type': 'application/json' }); res.end('{"type":"error","model":"claude-haiku-5-5","usage":{"input_tokens":10,"output_tokens":2}}'); } });
  try {
    const r = await request(t.port);
    assert.equal(r.status, 529);
    assert.ok(r.body.includes('"type":"error"'));
    await sleep(30);
    assert.equal(t.usages.at(-1).tokens.input_tokens, 10);
  } finally { t.close(); }
});

test('upstream connection error -> 502, nothing counted', async () => {
  const dead = http.createServer();
  const deadPort = await listen(dead);
  dead.close();
  const usages = [];
  const proxy = createProxy({ upstream: `http://127.0.0.1:${deadPort}`, apiKey: REAL_KEY, capUsd: 1, prices, onUsage: (s) => usages.push(s) });
  const port = await listen(proxy);
  try {
    const r = await request(port);
    assert.equal(r.status, 502);
    assert.ok(!r.body.includes(REAL_KEY));
    await sleep(30);
    assert.equal(usages.length, 0);
  } finally { proxy.closeAllConnections?.(); proxy.close(); }
});

test('CLI: summary and stdout never contain the key; SIGTERM writes summary', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'proxy-cli-'));
  const summary = path.join(dir, 'summary.json');
  const upstream = http.createServer((req, res) => {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    res.end(SSE);
  });
  const upPort = await listen(upstream);
  const child = spawn(process.execPath, [
    path.join(here, 'proxy.mjs'), '--port', '0', '--upstream', `http://127.0.0.1:${upPort}`,
    '--cap-usd', '5', '--prices', path.join(here, 'prices.json'), '--summary', summary,
  ], { env: { ...process.env, FUELIX_API_KEY: REAL_KEY } });
  let out = '';
  child.stdout.on('data', (d) => { out += d; });
  child.stderr.on('data', (d) => { out += d; });
  try {
    await new Promise((resolve, reject) => {
      const to = setTimeout(() => reject(new Error('no listening line: ' + out)), 5000);
      const iv = setInterval(() => { if (/listening \d+/.test(out)) { clearTimeout(to); clearInterval(iv); resolve(); } }, 20);
    });
    const port = Number(/listening (\d+)/.exec(out)[1]);
    const r = await request(port, { body: '{"model":"claude-sonnet-5-5"}' });
    assert.equal(r.status, 200);
    await sleep(100);
    const s = JSON.parse(fs.readFileSync(summary, 'utf8'));
    assert.equal(s.requests, 1);
    assert.equal(s.capped, false);
    assert.equal(s.tokens.output_tokens, 54);
    assert.ok(s.model_costs['claude-sonnet-5-5'] > 0);
    if (process.platform !== 'win32') {
      // Windows kills on SIGTERM without running handlers, so only check on POSIX.
      fs.rmSync(summary);
      child.kill('SIGTERM');
      await new Promise((r2) => child.on('exit', r2));
      assert.ok(fs.existsSync(summary));
    }
  } finally {
    child.kill();
    upstream.closeAllConnections?.();
    upstream.close();
  }
  assert.ok(!fs.readFileSync(summary, 'utf8').includes(REAL_KEY));
  assert.ok(!out.includes(REAL_KEY));
  assert.ok(!fs.readdirSync(dir).some((f) => f.endsWith('.tmp')));
});

test('CLI refuses to start without a key', async () => {
  const child = spawn(process.execPath, [
    path.join(here, 'proxy.mjs'), '--port', '0', '--upstream', 'http://127.0.0.1:1', '--cap-usd', '1',
    '--prices', path.join(here, 'prices.json'), '--summary', path.join(os.tmpdir(), 'x.json'),
  ], { env: { ...process.env, FUELIX_API_KEY: '' } });
  const code = await new Promise((r) => child.on('exit', r));
  assert.notEqual(code, 0);
});

test('model ids: @default and dated ids resolve to their price entry', () => {
  assert.equal(resolveModel('claude-haiku-5-5@default', prices), 'claude-haiku-5-5');
  assert.equal(resolveModel('claude-sonnet-5-5-20261201', prices), 'claude-sonnet-5-5');
  assert.equal(resolveModel('claude-sonnet-5-5@20261201', prices), 'claude-sonnet-5-5');
  assert.equal(resolveModel('mystery', prices), undefined);
  const one = { input_tokens: 1_000_000 };
  assert.ok(Math.abs(costOf(one, 'claude-haiku-5-5@default', prices) - 0.1) < 1e-9);
  assert.ok(Math.abs(costOf(one, 'claude-sonnet-5-5-20261201', prices) - 2) < 1e-9);
});

test('response model with @default is priced as haiku end to end', async () => {
  const body = JSON.stringify({ model: 'claude-haiku-5-5@default', usage: { input_tokens: 1_000_000, output_tokens: 0 } });
  const t = await setup({ capUsd: 100, handler: (q, res) => { res.writeHead(200, { 'content-type': 'application/json' }); res.end(body); } });
  try {
    await request(t.port, { body: '{"model":"claude-haiku-5-5","max_tokens":10}' });
    await sleep(30);
    const s = t.usages.at(-1);
    assert.ok(Math.abs(s.total_usd - 0.1) < 1e-9);
    assert.deepEqual(Object.keys(s.model_costs), ['claude-haiku-5-5']);
  } finally { t.close(); }
});

test('path allowlist: everything else is 404 and never reaches upstream', async () => {
  const t = await setup({ capUsd: 100, handler: sseHandler });
  try {
    for (const url of ['/v1//messages', '/v1/messages/', '/v1/./messages', '/v1/%2e/messages', '/v1/models', '/v1/messages%2fcount_tokens', '/v1/messages/count_tokens/', '/V1/messages', '/']) {
      const r = await request(t.port, { url });
      assert.equal(r.status, 404, url);
    }
    // absolute-form target
    const r = await new Promise((resolve, reject) => {
      const req = http.request({ host: '127.0.0.1', port: t.port, method: 'POST', path: 'http://evil.example/v1/messages' }, (res) => { res.resume(); res.on('end', () => resolve(res.statusCode)); });
      req.on('error', reject);
      req.end('{}');
    });
    assert.equal(r, 404);
    assert.equal(t.seen.length, 0);
    assert.equal(t.usages.length, 0);
  } finally { t.close(); }
});

test('allowed paths keep their query string', async () => {
  const t = await setup({ capUsd: 100, handler: (q, res) => { res.writeHead(200, { 'content-type': 'application/json' }); res.end('{}'); } });
  try {
    await request(t.port, { url: '/v1/messages/count_tokens?beta=true&x=1' });
    assert.equal(t.seen[0].url, '/v1/messages/count_tokens?beta=true&x=1');
  } finally { t.close(); }
});

test('concurrent requests: reservations stop the second one', async () => {
  // opus reservation for a 32000 max_tokens default is about $0.64; cap 1 fits one, not two.
  const t = await setup({ capUsd: 1, handler: (q, res) => {
    setTimeout(() => { res.writeHead(200, { 'content-type': 'application/json' }); res.end('{"model":"claude-opus-5-5","usage":{"input_tokens":1,"output_tokens":1}}'); }, 150);
  } });
  try {
    const [a, b] = await Promise.all([request(t.port), (async () => { await sleep(20); return request(t.port); })()]);
    assert.equal(a.status, 200);
    assert.equal(b.status, 429);
    assert.equal(t.seen.length, 1);
    // after the first settles, the reservation is released and a new request fits
    await sleep(30);
    const c = await request(t.port);
    assert.equal(c.status, 200);
  } finally { t.close(); }
});

test('aborted stream with no usage is charged the reservation', async () => {
  const t = await setup({ capUsd: 100, handler: (q, res) => {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    res.write('event: ping\ndata: {"type":"ping"}\n\n');
    setTimeout(() => res.destroy(), 20);
  } });
  try {
    const reqBody = '{"model":"claude-sonnet-5-5","max_tokens":1000}';
    await request(t.port, { body: reqBody }).catch(() => {});
    await sleep(80);
    const expected = ((Buffer.byteLength(reqBody) / 4) * 2 + 1000 * 10) / 1e6;
    const s = t.usages.at(-1);
    assert.ok(s, 'summary written');
    assert.ok(Math.abs(s.total_usd - expected) < 1e-12, `${s.total_usd} vs ${expected}`);
  } finally { t.close(); }
});

test('2xx JSON without usage is charged the reservation', async () => {
  const t = await setup({ capUsd: 100, handler: (q, res) => { res.writeHead(200, { 'content-type': 'application/json' }); res.end('not json'); } });
  try {
    await request(t.port, { body: '{"model":"claude-haiku-5-5","max_tokens":1000}' });
    await sleep(30);
    assert.ok(t.usages.at(-1).total_usd > 0);
  } finally { t.close(); }
});

test('CLI: key with an embedded newline fails startup without printing it', async () => {
  const bad = 'sk-secret-part-one\nsk-secret-part-two';
  const child = spawn(process.execPath, [
    path.join(here, 'proxy.mjs'), '--port', '0', '--upstream', 'http://127.0.0.1:1', '--cap-usd', '1',
    '--prices', path.join(here, 'prices.json'), '--summary', path.join(os.tmpdir(), 'x2.json'),
  ], { env: { ...process.env, FUELIX_API_KEY: bad } });
  let out = '';
  child.stdout.on('data', (d) => { out += d; });
  child.stderr.on('data', (d) => { out += d; });
  const code = await new Promise((r) => child.on('exit', r));
  assert.notEqual(code, 0);
  assert.ok(!out.includes('secret-part'));
});

test('CLI: prices file missing a model fails startup', async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'proxy-prices-'));
  const pf = path.join(dir, 'p.json');
  fs.writeFileSync(pf, JSON.stringify({ 'claude-sonnet-5-5': prices['claude-sonnet-5-5'] }));
  const child = spawn(process.execPath, [
    path.join(here, 'proxy.mjs'), '--port', '0', '--upstream', 'http://127.0.0.1:1', '--cap-usd', '1',
    '--prices', pf, '--summary', path.join(dir, 's.json'),
  ], { env: { ...process.env, FUELIX_API_KEY: REAL_KEY } });
  const code = await new Promise((r) => child.on('exit', r));
  assert.notEqual(code, 0);
});

test('a forward that throws returns 502 and the proxy keeps serving', async () => {
  const upstream = http.createServer((q, r) => r.end('{}'));
  const upPort = await listen(upstream);
  const proxy = createProxy({ upstream: `http://127.0.0.1:${upPort}`, apiKey: 'bad\nkey', capUsd: 1, prices });
  const port = await listen(proxy);
  try {
    assert.equal((await request(port)).status, 502);
    assert.equal((await request(port)).status, 502);
    assert.equal((await request(port, { url: '/nope' })).status, 404);
  } finally { proxy.closeAllConnections?.(); upstream.closeAllConnections?.(); proxy.close(); upstream.close(); }
});

// ---- fix round 2: abort accounting ----
const SONNET_BODY = '{"model":"claude-sonnet-5-5","max_tokens":1000}';
const sonnetReservation = ((Buffer.byteLength(SONNET_BODY) / 4) * 2 + 1000 * 10) / 1e6; // about 0.01

function abortingClient(port, body, { when }) {
  return new Promise((resolve) => {
    const req = http.request({ host: '127.0.0.1', port, method: 'POST', path: '/v1/messages' }, (res) => {
      res.on('error', () => {});
      res.on('close', resolve);
      if (when === 'data') res.once('data', () => req.destroy());
    });
    req.on('error', () => resolve());
    req.end(body);
    if (when === 'early') setTimeout(() => { req.destroy(); resolve(); }, 60);
  });
}

test('C1: client abort before upstream headers charges the reservation and releases it', async () => {
  let calls = 0;
  const t = await setup({ capUsd: sonnetReservation * 2.5, handler: (q, res) => {
    calls += 1;
    const delay = calls === 1 ? 300 : 0;
    setTimeout(() => {
      if (res.destroyed) return;
      res.writeHead(200, { 'content-type': 'application/json' });
      res.end('{"model":"claude-sonnet-5-5","usage":{"input_tokens":1,"output_tokens":1}}');
    }, delay);
  } });
  try {
    await abortingClient(t.port, SONNET_BODY, { when: 'early' });
    await sleep(150);
    const s = t.usages.at(-1);
    assert.ok(s, 'abort was charged');
    assert.ok(s.total_usd >= sonnetReservation - 1e-12, `${s.total_usd}`);
    // had the reservation leaked, 3 x reservation > cap and this would be 429
    const r = await request(t.port, { body: SONNET_BODY });
    assert.equal(r.status, 200);
  } finally { t.close(); }
});

test('C2: abort after message_start but before message_delta charges at least the reservation', async () => {
  const t = await setup({ capUsd: 100, handler: (q, res) => {
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    res.write(SSE.slice(0, SSE.indexOf('event: message_delta')));
    // never finishes
  } });
  try {
    await abortingClient(t.port, SONNET_BODY, { when: 'data' });
    await sleep(150);
    const s = t.usages.at(-1);
    assert.ok(s, 'abort was charged');
    assert.ok(s.total_usd >= sonnetReservation - 1e-12, `${s.total_usd} < ${sonnetReservation}`);
  } finally { t.close(); }
});

test('I1: slow client closing after upstream finished still settles', async () => {
  const pad = (': ' + 'x'.repeat(1000) + '\n').repeat(32 * 1024); // about 32 MB of SSE comments
  const t = await setup({ capUsd: sonnetReservation * 2.5, handler: (q, res) => {
    if (t.seen.length > 1) { res.writeHead(200, { 'content-type': 'application/json' }); res.end('{"model":"claude-sonnet-5-5","usage":{"input_tokens":1,"output_tokens":1}}'); return; }
    res.writeHead(200, { 'content-type': 'text/event-stream' });
    res.end(SSE.slice(0, SSE.indexOf('event: content_block_delta')) + pad);
  } });
  try {
    await new Promise((resolve) => {
      const req = http.request({ host: '127.0.0.1', port: t.port, method: 'POST', path: '/v1/messages' }, (res) => {
        res.pause(); // never read: proxy backs up
        res.on('error', () => {});
        setTimeout(() => { req.destroy(); resolve(); }, 300);
      });
      req.on('error', () => {});
      req.end(SONNET_BODY);
    });
    await sleep(200);
    const s = t.usages.at(-1);
    assert.ok(s, 'close was charged');
    assert.ok(s.total_usd >= sonnetReservation - 1e-12);
    const r = await request(t.port, { body: SONNET_BODY });
    assert.equal(r.status, 200);
  } finally { t.close(); }
});

test('connect refused is free and releases the reservation', async () => {
  const dead = http.createServer();
  const deadPort = await listen(dead);
  dead.close();
  const usages = [];
  const proxy = createProxy({ upstream: `http://127.0.0.1:${deadPort}`, apiKey: REAL_KEY, capUsd: sonnetReservation * 1.5, prices, onUsage: (s) => usages.push(s) });
  const port = await listen(proxy);
  try {
    // two requests would both be refused with 429 if the first reservation leaked
    assert.equal((await request(port, { body: SONNET_BODY })).status, 502);
    assert.equal((await request(port, { body: SONNET_BODY })).status, 502);
    assert.equal(usages.length, 0);
  } finally { proxy.closeAllConnections?.(); proxy.close(); }
});

test('a 33 MiB body gets 413 without contacting upstream', async () => {
  const t = await setup({ capUsd: 100, handler: sseHandler });
  try {
    const r = await request(t.port, { body: Buffer.alloc(33 * 1024 * 1024, 0x20) });
    assert.equal(r.status, 413);
  } finally {
    assert.equal(t.seen.length, 0);
    t.close();
  }
});
