#!/usr/bin/env node
// Thin client for the diagnostics API's /api/agent/* routes (Node 22 fetch).
// Each subcommand reads only the token it needs. Response bodies are never printed.
//   api.mjs budget --out <file>                         env AGENT_LEDGER_TOKEN
//   api.mjs create-run --issue n --label l --model m    env AGENT_LEDGER_TOKEN, writes run_id to GITHUB_OUTPUT
//   api.mjs finish-run --id n --body <file>             env AGENT_LEDGER_TOKEN
//   api.mjs evidence --issue n --out <file>             env AGENT_EVIDENCE_TOKEN (404 = no evidence, exit 0)
// All take DIAG_API_URL from the environment.
import fs from 'node:fs';
import { pathToFileURL } from 'node:url';
import { MIN_LEAK_LEN } from './guard.mjs';

const TIMEOUT_MS = 30000;

function args(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) if (argv[i].startsWith('--')) out[argv[i].slice(2)] = argv[++i] ?? '';
  return out;
}

function base() {
  const u = new URL(process.env.DIAG_API_URL || '');
  if (u.protocol !== 'https:') throw new Error('DIAG_API_URL must be https');
  return u.origin;
}

function token(name) {
  const t = (process.env[name] || '').trim();
  if (!t) throw new Error(`${name} is not set`);
  return t;
}

function posInt(v, what) {
  const n = Number(v);
  if (!Number.isSafeInteger(n) || n <= 0) throw new Error(`${what} must be a positive integer`);
  return n;
}

async function call(method, path, tokenName, body) {
  const res = await fetch(base() + path, {
    method,
    headers: {
      authorization: `Bearer ${token(tokenName)}`,
      ...(body ? { 'content-type': 'application/json' } : {}),
    },
    body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(TIMEOUT_MS),
  });
  return res;
}

// Finishes a ledger row. A 409 means the row was already finished, which happens when a
// failed job is re-run and reuses preflight's run id. That spend must not vanish, so a NEW
// row (label + ':rerun') is opened and finished, charged at least the run cap.
export async function finishRun({ id, body, issue, label, model, capUsd, call, log = console.log }) {
  const res = await call('POST', `/api/agent/runs/${id}/finish`, body);
  log(`finish-run: HTTP ${res.status} outcome=${body.outcome}`);
  if (res.status >= 200 && res.status < 300) return true;
  if (res.status !== 409) return false;
  log('finish-run: row already finished (re-run); opening a new :rerun row charged the run cap');
  const cap = Number(capUsd);
  const charge = Math.max(Number.isFinite(body.est_usd) ? body.est_usd : 0, Number.isFinite(cap) && cap > 0 ? cap : 20);
  const created = await call('POST', '/api/agent/runs', {
    issue_number: posInt(issue, 'issue'), label: `${String(label)}:rerun`, model: String(model),
  });
  if (created.status !== 201) { log(`finish-run: rerun create HTTP ${created.status}`); return false; }
  const newId = posInt((await created.json()).id, 'run id');
  const res2 = await call('POST', `/api/agent/runs/${newId}/finish`, { ...body, est_usd: Math.min(charge, 99999) });
  log(`finish-run: rerun row ${newId} HTTP ${res2.status}`);
  return res2.status >= 200 && res2.status < 300;
}

// Masks evidence log lines in the rest of the job's log (best effort; the guard is the check).
function maskEvidence(evidence) {
  const lines = new Set();
  for (const r of Array.isArray(evidence?.reports) ? evidence.reports : []) {
    for (const l of Array.isArray(r?.log_tail) ? r.log_tail : []) {
      const t = typeof l === 'string' ? l.trim() : '';
      if (t.length >= MIN_LEAK_LEN && !/[\r\n]/.test(t)) lines.add(t);
    }
  }
  for (const l of lines) process.stdout.write(`::add-mask::${l}\n`);
  return lines.size;
}

async function main() {
  const [cmd, ...rest] = process.argv.slice(2);
  const a = args(rest);
  switch (cmd) {
    case 'budget': {
      const res = await call('GET', '/api/agent/budget', 'AGENT_LEDGER_TOKEN');
      if (res.status !== 200) { console.log(`budget: HTTP ${res.status}`); process.exit(1); }
      const b = await res.json();
      fs.writeFileSync(a.out, JSON.stringify(b));
      console.log(`budget: ${b.month} spent $${Number(b.spent_usd).toFixed(2)} of $${Number(b.cap_usd).toFixed(2)}`);
      break;
    }
    case 'create-run': {
      const body = { issue_number: posInt(a.issue, 'issue'), label: String(a.label), model: String(a.model) };
      const res = await call('POST', '/api/agent/runs', 'AGENT_LEDGER_TOKEN', body);
      if (res.status !== 201) { console.log(`create-run: HTTP ${res.status}`); process.exit(1); }
      const id = posInt((await res.json()).id, 'run id');
      fs.appendFileSync(process.env.GITHUB_OUTPUT, `run_id=${id}\n`);
      console.log(`create-run: id ${id}`);
      break;
    }
    case 'finish-run': {
      const body = JSON.parse(fs.readFileSync(a.body, 'utf8'));
      const ok = await finishRun({
        id: posInt(a.id, 'id'), body, issue: a.issue, label: a.label, model: a.model, capUsd: a.cap,
        call: (method, path, b) => call(method, path, 'AGENT_LEDGER_TOKEN', b),
      });
      if (!ok) process.exit(1);
      break;
    }
    case 'evidence': {
      const n = posInt(a.issue, 'issue');
      const res = await call('GET', `/api/agent/issues/${n}/evidence`, 'AGENT_EVIDENCE_TOKEN');
      if (res.status === 404) { console.log('evidence: none for this issue'); break; }
      if (res.status !== 200) { console.log(`evidence: HTTP ${res.status}`); process.exit(1); }
      const text = await res.text();
      const ev = JSON.parse(text);
      const masked = maskEvidence(ev);
      fs.writeFileSync(a.out, text, { mode: 0o600 });
      console.log(`evidence: ${Array.isArray(ev.reports) ? ev.reports.length : 0} report(s), ${masked} line(s) masked`);
      break;
    }
    default:
      console.error('usage: api.mjs budget|create-run|finish-run|evidence ...');
      process.exit(2);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((e) => {
    // Only our own Error messages are printed. A SyntaxError from JSON.parse can quote
    // part of the response (evidence), so other errors print their name only.
    const own = e?.constructor === Error;
    console.log(`api: ${own ? String(e.message).slice(0, 200) : `failed (${String(e?.name || 'error')})`}`);
    process.exit(1);
  });
}
