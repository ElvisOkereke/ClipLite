import { test } from 'node:test';
import assert from 'node:assert/strict';
import { decide, budgetOk, OWNER_ID, LABEL_CAPS } from './preflight.mjs';

const budget = (spent, cap = 50) => ({ month: '2026-12', spent_usd: spent, cap_usd: cap, remaining_usd: cap - spent });

function ev({ label = 'agent:fix', sender = OWNER_ID, pr = false, action = 'labeled', labels } = {}) {
  const issue = { number: 12, title: 't', body: 'b', labels: (labels || [label]).map((name) => ({ name })) };
  if (pr) issue.pull_request = { url: 'https://api.github.com/repos/x/y/pulls/12' };
  return { action, issue, label: { name: label }, sender: { id: sender, login: 'someone' } };
}

const base = { ownerId: OWNER_ID, labelCaps: LABEL_CAPS, designMerged: false };

test('refuses a non-owner sender', () => {
  const r = decide({ ...base, event: ev({ sender: 1234 }), budget: budget(0) });
  assert.equal(r.run, false);
  assert.equal(r.reason, 'not_owner');
});

test('refuses a sender id given as a string', () => {
  const r = decide({ ...base, event: ev({ sender: String(OWNER_ID) }), budget: budget(0) });
  assert.equal(r.run, false);
  assert.equal(r.reason, 'not_owner');
});

test('refuses a labelled pull request', () => {
  const r = decide({ ...base, event: ev({ pr: true }), budget: budget(0) });
  assert.equal(r.run, false);
  assert.equal(r.reason, 'not_issue');
});

test('refuses a non-labeled action', () => {
  const r = decide({ ...base, event: ev({ action: 'opened' }), budget: budget(0) });
  assert.equal(r.run, false);
  assert.equal(r.reason, 'not_labeled');
});

test('refuses an unknown label', () => {
  for (const label of ['bug', 'agent:opus', 'agent:running', 'agent:fixx']) {
    const r = decide({ ...base, event: ev({ label }), budget: budget(0) });
    assert.equal(r.run, false, label);
    assert.equal(r.reason, 'unknown_label', label);
  }
});

test('refuses build without a merged design', () => {
  const r = decide({ ...base, event: ev({ label: 'agent:build' }), budget: budget(0) });
  assert.equal(r.run, false);
  assert.equal(r.reason, 'design_not_merged');
});

test('accepts build with a merged design, with the build cap', () => {
  const r = decide({ ...base, designMerged: true, event: ev({ label: 'agent:build' }), budget: budget(0) });
  assert.equal(r.run, true);
  assert.equal(r.capUsd, 20);
  assert.equal(r.kind, 'build');
  assert.equal(r.timeoutMinutes, 120);
});

test('refuses over budget with reason over_budget', () => {
  const r = decide({ ...base, event: ev(), budget: budget(46) });
  assert.equal(r.run, false);
  assert.equal(r.reason, 'over_budget');
});

test('refuses when the budget is missing or malformed', () => {
  for (const b of [undefined, null, {}, { spent_usd: 'x', cap_usd: 50 }, { spent_usd: 1, cap_usd: Number.NaN }]) {
    const r = decide({ ...base, event: ev(), budget: b });
    assert.equal(r.run, false);
    assert.equal(r.reason, 'budget_unavailable');
  }
});

test('accepts owner + agent:fix + 40 of 50 with cap 5 on sonnet', () => {
  const r = decide({ ...base, event: ev(), budget: budget(40) });
  assert.equal(r.run, true);
  assert.equal(r.reason, 'ok');
  assert.equal(r.label, 'agent:fix');
  assert.equal(r.kind, 'fix');
  assert.equal(r.capUsd, 5);
  assert.equal(r.model, 'claude-sonnet-5-5');
  assert.equal(r.timeoutMinutes, 60);
  assert.equal(r.issue, 12);
});

test('agent:opus present selects the opus model', () => {
  const r = decide({ ...base, event: ev({ labels: ['bug', 'agent:opus', 'agent:fix'] }), budget: budget(0) });
  assert.equal(r.run, true);
  assert.equal(r.model, 'claude-opus-5-5');
});

test('design gets the design cap and timeout', () => {
  const r = decide({ ...base, event: ev({ label: 'agent:design' }), budget: budget(0) });
  assert.equal(r.run, true);
  assert.equal(r.capUsd, 3);
  assert.equal(r.timeoutMinutes, 30);
});

test('budgetOk: exactly at the cap passes, a cent over fails', () => {
  assert.deepEqual(budgetOk(budget(45), 5), { ok: true, reason: 'ok' });
  assert.deepEqual(budgetOk(budget(45.01), 5), { ok: false, reason: 'over_budget' });
  assert.deepEqual(budgetOk(null, 5), { ok: false, reason: 'budget_unavailable' });
});

test('budgetOk: open reservations (calls in flight) count against the month', () => {
  assert.deepEqual(budgetOk({ ...budget(40), reserved_usd: 5 }, 5), { ok: true, reason: 'ok' });
  assert.deepEqual(budgetOk({ ...budget(40), reserved_usd: 5.01 }, 5), { ok: false, reason: 'over_budget' });
  assert.deepEqual(budgetOk({ ...budget(40), reserved_usd: 'x' }, 5), { ok: false, reason: 'budget_unavailable' });
});
