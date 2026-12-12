import { test } from 'node:test';
import assert from 'node:assert/strict';
import { finishRun } from './api.mjs';

function fakeServer(responses) {
  const calls = [];
  const call = async (method, path, body) => {
    calls.push({ method, path, body });
    const r = responses.shift();
    return { status: r.status, json: async () => r.json };
  };
  return { calls, call };
}

const body = { input_tokens: 1, output_tokens: 2, cache_read_tokens: 0, cache_write_tokens: 0, est_usd: 0.4, outcome: 'pr' };
const quiet = () => {};

test('finishRun: a normal finish posts once', async () => {
  const s = fakeServer([{ status: 200 }]);
  assert.equal(await finishRun({ id: 7, body, issue: 3, label: 'agent:fix', model: 'm', capUsd: 5, call: s.call, log: quiet }), true);
  assert.equal(s.calls.length, 1);
  assert.equal(s.calls[0].path, '/api/agent/runs/7/finish');
});

test('I6: a 409 (re-run of a finished row) opens a NEW :rerun row charged the cap', async () => {
  const s = fakeServer([{ status: 409 }, { status: 201, json: { id: 99 } }, { status: 200 }]);
  assert.equal(await finishRun({ id: 7, body, issue: 3, label: 'agent:fix', model: 'claude-sonnet-5-5', capUsd: 5, call: s.call, log: quiet }), true);
  assert.equal(s.calls.length, 3);
  assert.deepEqual(s.calls[1], { method: 'POST', path: '/api/agent/runs', body: { issue_number: 3, label: 'agent:fix:rerun', model: 'claude-sonnet-5-5' } });
  assert.equal(s.calls[2].path, '/api/agent/runs/99/finish');
  assert.equal(s.calls[2].body.est_usd, 5);
  assert.equal(s.calls[2].body.outcome, 'pr');
});

test('I6: rerun with an unknown cap charges the largest label cap', async () => {
  const s = fakeServer([{ status: 409 }, { status: 201, json: { id: 5 } }, { status: 200 }]);
  await finishRun({ id: 1, body, issue: 3, label: 'agent:build', model: 'm', capUsd: undefined, call: s.call, log: quiet });
  assert.equal(s.calls[2].body.est_usd, 20);
});

test('finishRun: other errors and a failed rerun create report failure', async () => {
  assert.equal(await finishRun({ id: 1, body, issue: 3, label: 'l', model: 'm', capUsd: 5, call: fakeServer([{ status: 500 }]).call, log: quiet }), false);
  assert.equal(await finishRun({ id: 1, body, issue: 3, label: 'l', model: 'm', capUsd: 5, call: fakeServer([{ status: 409 }, { status: 400 }]).call, log: quiet }), false);
});
