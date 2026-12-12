import { test } from 'node:test';
import assert from 'node:assert/strict';
import { finishRun, createRunBody, requestOidc, openSession, apiBase, oidcAudience, evidenceDisposition } from './api.mjs';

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

const noSleep = async () => {};

test('finishRun: posts outcome and pr_url only, once', async () => {
  const s = fakeServer([{ status: 200 }]);
  const body = { outcome: 'pr', pr_url: 'https://github.com/o/r/pull/3' };
  assert.equal(await finishRun({ id: 7, body, call: s.call, log: quiet, sleep: noSleep }), true);
  assert.equal(s.calls.length, 1);
  assert.equal(s.calls[0].path, '/api/agent/runs/7/finish');
  assert.deepEqual(s.calls[0].body, body);
});

test('finishRun: a 409 is success only on a re-run of failed jobs (row from an earlier attempt); no new row', async () => {
  const s = fakeServer([{ status: 409 }]);
  assert.equal(await finishRun({ id: 7, body: { outcome: 'error' }, rerun: true, call: s.call, log: quiet, sleep: noSleep }), true);
  assert.equal(s.calls.length, 1);
  const own = fakeServer([{ status: 409 }]);
  assert.equal(await finishRun({ id: 7, body: { outcome: 'error' }, rerun: false, call: own.call, log: quiet, sleep: noSleep }), false,
    'on its own attempt, something else finished the row');
});

test('finishRun: retries 5xx and network errors twice, not 4xx', async () => {
  const s = fakeServer([{ status: 503 }, { status: 502 }, { status: 200 }]);
  const slept = [];
  assert.equal(await finishRun({ id: 1, body: { outcome: 'pr' }, call: s.call, log: quiet, sleep: async (ms) => slept.push(ms) }), true);
  assert.equal(s.calls.length, 3);
  assert.deepEqual(slept, [2000, 5000]);
  const down = fakeServer([{ status: 500 }, { status: 500 }, { status: 500 }, { status: 200 }]);
  assert.equal(await finishRun({ id: 1, body: { outcome: 'pr' }, call: down.call, log: quiet, sleep: noSleep }), false);
  assert.equal(down.calls.length, 3, 'three attempts in all');
  let n = 0;
  const flaky = async () => { if (n++ === 0) throw Object.assign(new Error('x'), { name: 'TimeoutError' }); return { status: 200 }; };
  assert.equal(await finishRun({ id: 1, body: { outcome: 'pr' }, call: flaky, log: quiet, sleep: noSleep }), true);
  for (const status of [400, 401, 404]) {
    const c = fakeServer([{ status }, { status: 200 }]);
    assert.equal(await finishRun({ id: 1, body: { outcome: 'error' }, call: c.call, log: quiet, sleep: noSleep }), false);
    assert.equal(c.calls.length, 1);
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

test('evidenceDisposition: the agent job treats any 404 as none; publish only the server\'s no_evidence', async () => {
  const r = (status, json) => ({ status, json: async () => json });
  assert.equal(await evidenceDisposition(r(200), { strictNone: true }), 'write');
  assert.equal(await evidenceDisposition(r(404, { code: 'not_found' }), { strictNone: false }), 'none');
  assert.equal(await evidenceDisposition(r(404, { code: 'no_evidence' }), { strictNone: true }), 'none');
  for (const res of [r(404, { code: 'not_found' }), r(404, {}), { status: 404, json: async () => { throw new SyntaxError('x'); } },
    r(409, { code: 'evidence_cleared' }), r(409, { code: 'no_session' }), r(409, { code: 'already_finished' }), r(401), r(500)]) {
    assert.equal(await evidenceDisposition(res, { strictNone: true }), 'fail', JSON.stringify(res.status));
  }
  assert.equal(await evidenceDisposition(r(401), { strictNone: false }), 'fail');
});

test('oidcAudience: OIDC_AUDIENCE when set (https, no trailing slash), else the API origin', () => {
  assert.equal(oidcAudience({ DIAG_API_URL: 'https://diag.example/x' }), 'https://diag.example');
  assert.equal(oidcAudience({ DIAG_API_URL: 'https://diag.example', OIDC_AUDIENCE: 'https://run.app.example/' }), 'https://run.app.example');
  assert.throws(() => oidcAudience({ DIAG_API_URL: 'https://diag.example', OIDC_AUDIENCE: 'http://x' }));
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
