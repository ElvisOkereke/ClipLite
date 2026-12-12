import { test } from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import { finishRun, createRunBody, handoffKey, seal, unseal, requestOidc, openSession, apiBase } from './api.mjs';

function fakeServer(responses) {
  const calls = [];
  const call = async (method, path, auth, body) => {
    // finishRun's call takes (method, path, body); openSession's takes (method, path, auth, body).
    calls.push(body === undefined ? { method, path, body: auth } : { method, path, auth, body });
    const r = responses.shift();
    return { status: r.status, json: async () => r.json };
  };
  return { calls, call };
}

const quiet = () => {};

test('finishRun: posts outcome and pr_url only, once', async () => {
  const s = fakeServer([{ status: 200 }]);
  const body = { outcome: 'pr', pr_url: 'https://github.com/o/r/pull/3' };
  assert.equal(await finishRun({ id: 7, body, call: s.call, log: quiet }), true);
  assert.equal(s.calls.length, 1);
  assert.equal(s.calls[0].path, '/api/agent/runs/7/finish');
  assert.deepEqual(s.calls[0].body, body);
});

test('finishRun: a 409 (re-run of failed jobs reusing a finished row) is success and opens no new row', async () => {
  const s = fakeServer([{ status: 409 }]);
  assert.equal(await finishRun({ id: 7, body: { outcome: 'error' }, call: s.call, log: quiet }), true);
  assert.equal(s.calls.length, 1);
});

test('finishRun: other errors report failure', async () => {
  for (const status of [400, 401, 404, 500]) {
    assert.equal(await finishRun({ id: 1, body: { outcome: 'error' }, call: fakeServer([{ status }]).call, log: quiet }), false);
  }
});

test('createRunBody: carries the GitHub run id and attempt; attempt 2+ is a :rerun row', () => {
  assert.deepEqual(createRunBody({ issue: '3', label: 'agent:fix', model: 'claude-sonnet-5-5', ghRunId: '123456', ghAttempt: '1' }), {
    issue_number: 3, label: 'agent:fix', model: 'claude-sonnet-5-5', github_run_id: 123456, github_run_attempt: 1,
  });
  const re = createRunBody({ issue: 3, label: 'agent:build', model: 'm', ghRunId: 9, ghAttempt: 2 });
  assert.equal(re.label, 'agent:build:rerun');
  assert.equal(re.github_run_attempt, 2);
  assert.equal('cap_usd' in re, false, 'the server derives the cap from the label');
  for (const bad of [{ ghRunId: '' }, { ghAttempt: '0' }, { ghRunId: '1e3x' }, { issue: '-1' }]) {
    assert.throws(() => createRunBody({ issue: 3, label: 'agent:fix', model: 'm', ghRunId: 9, ghAttempt: 1, ...bad }));
  }
});

test('handoff: the key is deterministic per (ledger token, row) and differs otherwise', () => {
  const a = handoffKey('ledger-secret', 7);
  assert.equal(a.publicB64, handoffKey('ledger-secret', 7).publicB64);
  assert.notEqual(a.publicB64, handoffKey('ledger-secret', 8).publicB64);
  assert.notEqual(a.publicB64, handoffKey('other-secret', 7).publicB64);
  assert.equal(Buffer.from(a.publicB64, 'base64url').length, 32);
  assert.ok(!a.publicB64.includes('ledger'));
});

test('handoff: seal/unseal round trip; the sealed form does not contain the token; wrong key or tamper fails', () => {
  const token = crypto.randomBytes(32).toString('base64url');
  const k = handoffKey('ledger-secret', 7);
  const sealed = seal(token, k.publicB64);
  assert.ok(!sealed.includes(token));
  assert.ok(!sealed.includes(Buffer.from(token).toString('base64')));
  assert.match(sealed, /^[A-Za-z0-9_-]+$/);
  assert.notEqual(sealed, seal(token, k.publicB64), 'ephemeral key and iv: a fresh ciphertext each time');
  assert.equal(unseal(sealed, k.privateKey), token);
  assert.throws(() => unseal(sealed, handoffKey('ledger-secret', 8).privateKey), /does not open/);
  const buf = Buffer.from(sealed, 'base64url');
  buf[buf.length - 1] ^= 1;
  assert.throws(() => unseal(buf.toString('base64url'), k.privateKey), /does not open/);
  assert.throws(() => unseal('', k.privateKey), /malformed/);
  assert.throws(() => seal(token, 'short'), /malformed/);
});

test('requestOidc: asks for the API audience with the runner token and returns the JWT', async () => {
  let seen;
  const fetchImpl = async (url, init) => { seen = { url, init }; return { status: 200, json: async () => ({ value: 'h.p.s' }) }; };
  const jwt = await requestOidc({
    requestUrl: 'https://token.actions.example/x?api-version=2.0', requestToken: 'rt', audience: 'https://diag.example', fetchImpl,
  });
  assert.equal(jwt, 'h.p.s');
  const u = new URL(seen.url);
  assert.equal(u.searchParams.get('audience'), 'https://diag.example');
  assert.equal(u.searchParams.get('api-version'), '2.0');
  assert.equal(seen.init.headers.authorization, 'bearer rt');
});

test('requestOidc: fails without id-token permission, on HTTP errors and on a malformed body', async () => {
  await assert.rejects(requestOidc({ requestUrl: '', requestToken: '', audience: 'a' }), /id-token: write/);
  const f = (status, json) => async () => ({ status, json: async () => json });
  const base = { requestUrl: 'https://t.example/x', requestToken: 'rt', audience: 'a' };
  await assert.rejects(requestOidc({ ...base, fetchImpl: f(403, {}) }), /HTTP 403/);
  await assert.rejects(requestOidc({ ...base, fetchImpl: f(200, { value: 'nope' }) }), /malformed/);
});

test('openSession: posts the OIDC token without a bearer, masks the run token before returning it', async () => {
  const token = 'A'.repeat(43);
  const s = fakeServer([{ status: 200, json: { run_token: token } }]);
  const masked = [];
  assert.equal(await openSession({ id: 5, oidcToken: 'h.p.s', call: s.call, mask: (v) => masked.push(v) }), token);
  assert.deepEqual(s.calls[0], { method: 'POST', path: '/api/agent/runs/5/session', auth: null, body: { oidc_token: 'h.p.s' } });
  assert.deepEqual(masked, [token]);
});

test('openSession: 403/409 and malformed tokens fail, and nothing is masked or returned', async () => {
  for (const r of [{ status: 403 }, { status: 409 }, { status: 200, json: { run_token: 'x y' } }, { status: 200, json: {} }]) {
    const masked = [];
    await assert.rejects(openSession({ id: 5, oidcToken: 'h.p.s', call: fakeServer([r]).call, mask: (v) => masked.push(v) }));
    assert.deepEqual(masked, []);
  }
});

test('apiBase: https only, origin only', () => {
  assert.equal(apiBase('https://diag.example/'), 'https://diag.example');
  assert.throws(() => apiBase('http://diag.example'));
  assert.throws(() => apiBase(''));
});
