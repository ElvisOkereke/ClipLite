#!/usr/bin/env node
// Decides whether a label event may start an agent run. Node built-ins only.
// CLI:
//   preflight.mjs decide   env: GITHUB_EVENT_PATH, GITHUB_OUTPUT, BUDGET_FILE, GH_TOKEN (build only)
//   preflight.mjs recheck --budget <file> --cap <usd>   exit 0 when the run still fits the month
import fs from 'node:fs';
import { execFileSync } from 'node:child_process';
import { pathToFileURL } from 'node:url';

export const OWNER_ID = 57872669;
export const LABEL_CAPS = { 'agent:fix': 5, 'agent:upkeep': 5, 'agent:design': 3, 'agent:build': 20 };
export const TIMEOUTS = { fix: 60, upkeep: 60, design: 30, build: 120 };
export const MODELS = { sonnet: 'claude-sonnet-5-5', opus: 'claude-opus-5-5' };
const MICRO = 1e6;

export function budgetOk(budget, capUsd) {
  const spent = budget?.spent_usd;
  const cap = budget?.cap_usd;
  if (!Number.isFinite(spent) || !Number.isFinite(cap) || cap <= 0 || !Number.isFinite(capUsd)) {
    return { ok: false, reason: 'budget_unavailable' };
  }
  // Compare in micro-dollars so 45 + 5 <= 50 is not lost to float error.
  if (Math.round((spent + capUsd) * MICRO) > Math.round(cap * MICRO)) return { ok: false, reason: 'over_budget' };
  return { ok: true, reason: 'ok' };
}

export function decide({ event, ownerId = OWNER_ID, budget, labelCaps = LABEL_CAPS, designMerged = false }) {
  const no = (reason) => ({ run: false, reason });
  if (!event || event.action !== 'labeled') return no('not_labeled');
  const issue = event.issue;
  if (!issue || typeof issue !== 'object' || issue.pull_request !== undefined) return no('not_issue');
  if (!Number.isSafeInteger(issue.number) || issue.number <= 0) return no('not_issue');
  if (typeof event.sender?.id !== 'number' || event.sender.id !== ownerId) return no('not_owner');
  const label = event.label?.name;
  if (typeof label !== 'string' || !Object.hasOwn(labelCaps, label)) return no('unknown_label');
  const kind = label.slice('agent:'.length);
  if (!Object.hasOwn(TIMEOUTS, kind)) return no('unknown_label');
  if (kind === 'build' && designMerged !== true) return no('design_not_merged');
  const capUsd = labelCaps[label];
  const b = budgetOk(budget, capUsd);
  if (!b.ok) return no(b.reason);
  const names = Array.isArray(issue.labels) ? issue.labels.map((l) => l?.name) : [];
  const model = names.includes('agent:opus') ? MODELS.opus : MODELS.sonnet;
  return { run: true, reason: 'ok', label, kind, capUsd, model, timeoutMinutes: TIMEOUTS[kind], issue: issue.number };
}

const SPEC_PATH = /^docs\/superpowers\/specs\/[A-Za-z0-9._\-/]+\.md$/;

// A merged PR whose head branch is agent/design-<n>. Returns the spec files it added.
export function mergedDesign(issueNumber, run = execFileSync) {
  if (!Number.isSafeInteger(issueNumber) || issueNumber <= 0) return { merged: false, files: [] };
  try {
    const out = run('gh', ['pr', 'list', '--state', 'merged', '--head', `agent/design-${issueNumber}`, '--json', 'number,files'], {
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
    });
    const prs = JSON.parse(out);
    if (!Array.isArray(prs) || prs.length === 0) return { merged: false, files: [] };
    const files = prs.flatMap((p) => (Array.isArray(p.files) ? p.files.map((f) => f?.path) : []))
      .filter((p) => typeof p === 'string' && SPEC_PATH.test(p));
    return { merged: true, files: [...new Set(files)].slice(0, 10) };
  } catch {
    return { merged: false, files: [] };
  }
}

function readJson(file) {
  try { return JSON.parse(fs.readFileSync(file, 'utf8')); } catch { return undefined; }
}

function writeOutputs(obj) {
  const lines = Object.entries(obj).map(([k, v]) => {
    const s = String(v);
    if (/[\r\n]/.test(s)) throw new Error(`output ${k} has a newline`);
    return `${k}=${s}`;
  });
  const file = process.env.GITHUB_OUTPUT;
  if (file) fs.appendFileSync(file, lines.join('\n') + '\n');
  else console.log(lines.join('\n'));
}

function args(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) if (argv[i].startsWith('--')) out[argv[i].slice(2)] = argv[++i];
  return out;
}

function main() {
  const [cmd = 'decide', ...rest] = process.argv.slice(2);
  if (cmd === 'recheck') {
    const a = args(rest);
    const r = budgetOk(readJson(a.budget), Number(a.cap));
    console.log(`budget recheck: ${r.reason}`);
    process.exit(r.ok ? 0 : 1);
  }
  if (cmd !== 'decide') { console.error('usage: preflight.mjs decide | recheck --budget <file> --cap <usd>'); process.exit(2); }
  const event = readJson(process.env.GITHUB_EVENT_PATH || '');
  const budget = process.env.BUDGET_FILE ? readJson(process.env.BUDGET_FILE) : undefined;
  const ownerId = process.env.OWNER_ID ? Number(process.env.OWNER_ID) : OWNER_ID;
  let design = { merged: false, files: [] };
  if (event?.label?.name === 'agent:build' && event?.sender?.id === ownerId) design = mergedDesign(event?.issue?.number);
  const r = decide({ event, ownerId, budget, labelCaps: LABEL_CAPS, designMerged: design.merged });
  // Only fixed strings and numbers reach the log and the outputs.
  console.log(`preflight: run=${r.run} reason=${r.reason}`);
  writeOutputs({
    run: r.run ? 'true' : 'false',
    reason: r.reason,
    label: r.label || '',
    kind: r.kind || '',
    cap_usd: r.capUsd ?? '',
    model: r.model || '',
    timeout_minutes: r.timeoutMinutes ?? 30,
    issue: Number.isSafeInteger(event?.issue?.number) ? event.issue.number : '',
    design_files: JSON.stringify(r.run && r.kind === 'build' ? design.files : []),
  });
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main();
