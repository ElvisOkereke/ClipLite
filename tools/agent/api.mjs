#!/usr/bin/env node
// Thin client for the diagnostics API's /api/agent/* routes (Node 22 fetch, built-ins only).
// Each subcommand reads only the credential it needs. Response bodies are never printed.
//   api.mjs budget --out <file>                                  env AGENT_LEDGER_TOKEN
//   api.mjs create-run --issue n --label l --model m --gh-run-id r --gh-attempt a
//                                                                env AGENT_LEDGER_TOKEN
//       Opens the ledger row for this GitHub run attempt (label + ':rerun' from attempt 2).
//       Writes run_id and row_attempt to GITHUB_OUTPUT.
//   api.mjs session --id n                                       env ACTIONS_ID_TOKEN_REQUEST_URL/_TOKEN
//       Requests a GitHub OIDC token (audience OIDC_AUDIENCE, default the DIAG_API_URL
//       origin) and exchanges it for the run token. Masks both; writes run_token to the
//       step's GITHUB_OUTPUT. The server freezes the run's evidence at this moment.
//   api.mjs evidence --id n --out <file>                         env AGENT_RUN_TOKEN
//       The run's evidence snapshot. 404 = no evidence (exit 0, no file).
//   api.mjs evidence-snapshot --id n --out <file>                env AGENT_LEDGER_TOKEN
//       The same snapshot for the publish job. Only 404 `no_evidence` (the session opened
//       without evidence) means "none" (exit 0, no file); anything else fails (exit 1).
//   api.mjs finish-run --id n --body <file> [--rerun true]       env AGENT_LEDGER_TOKEN
// Evidence log lines are masked. All take DIAG_API_URL from the environment.
import fs from 'node:fs';
import { pathToFileURL } from 'node:url';
import { MIN_LEAK_LEN } from './guard.mjs';

const TIMEOUT_MS = 30000;

function args(argv) {
  const out = {};
  for (let i = 0; i < argv.length; i++) if (argv[i].startsWith('--')) out[argv[i].slice(2)] = argv[++i] ?? '';
  return out;
}

export function apiBase(raw = process.env.DIAG_API_URL) {
  const u = new URL(raw || '');
  if (u.protocol !== 'https:') throw new Error('DIAG_API_URL must be https');
  return u.origin;
}

// The OIDC audience: OIDC_AUDIENCE when set (it must equal the server's configured
// audience), else the API origin. Not secret.
export function oidcAudience(env = process.env) {
  const a = (env.OIDC_AUDIENCE || '').trim();
  if (!a) return apiBase(env.DIAG_API_URL);
  if (!/^https:\/\/[^\s]+$/.test(a)) throw new Error('OIDC_AUDIENCE must be an https URL');
  return a.replace(/\/+$/, '');
}

function envToken(name) {
  const t = (process.env[name] || '').trim();
  if (!t) throw new Error(`${name} is not set`);
  return t;
}

export function posInt(v, what) {
  const n = Number(v);
  if (!Number.isSafeInteger(n) || n <= 0) throw new Error(`${what} must be a positive integer`);
  return n;
}

// auth: a bearer token, or null for the session route (it authenticates by its body).
async function call(method, path, auth, body) {
  return fetch(apiBase() + path, {
    method,
    headers: {
      ...(auth ? { authorization: `Bearer ${auth}` } : {}),
      ...(body ? { 'content-type': 'application/json' } : {}),
    },
    body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(TIMEOUT_MS),
  });
}

function writeOutputs(obj) {
  const file = process.env.GITHUB_OUTPUT;
  if (!file) throw new Error('GITHUB_OUTPUT is not set');
  const lines = Object.entries(obj).map(([k, v]) => {
    const s = String(v);
    if (/[\r\n]/.test(s)) throw new Error(`output ${k} has a newline`);
    return `${k}=${s}\n`;
  });
  fs.appendFileSync(file, lines.join(''));
}

const mask = (v) => process.stdout.write(`::add-mask::${v}\n`);

// --- Ledger row ----------------------------------------------------------

// The row for one GitHub run attempt. The server keeps one row per (run id, attempt); a
// later attempt ("Re-run all jobs") opens its own row, labelled '<label>:rerun' (same cap).
export function createRunBody({ issue, label, model, ghRunId, ghAttempt }) {
  const attempt = posInt(ghAttempt, 'github run attempt');
  return {
    issue_number: posInt(issue, 'issue'),
    label: attempt > 1 ? `${String(label)}:rerun` : String(label),
    model: String(model),
    github_run_id: posInt(ghRunId, 'github run id'),
    github_run_attempt: attempt,
  };
}

const RETRY_DELAYS_MS = [2000, 5000];

// Closes a row with outcome and pr_url only (the server meters spend itself). Retries a
// 5xx or a network error/timeout up to twice. A 409 means the row was already finished:
// that is expected only on a "Re-run failed jobs" attempt (`rerun`), which reuses
// preflight's row from an earlier attempt and cannot open a session on it. On the row's own
// attempt a 409 means something else finished it, which is reported as a failure.
export async function finishRun({ id, body, rerun = false, call, log = console.log, sleep = (ms) => new Promise((r) => setTimeout(r, ms)) }) {
  for (let i = 0; ; i++) {
    let status;
    try {
      status = (await call('POST', `/api/agent/runs/${id}/finish`, body)).status;
    } catch (e) {
      status = `network (${String(e?.name || 'error')})`;
    }
    log(`finish-run: ${typeof status === 'number' ? `HTTP ${status}` : status} outcome=${body.outcome}`);
    if (typeof status === 'number' && status >= 200 && status < 300) return true;
    if (status === 409) {
      if (rerun) { log('finish-run: the row was finished by an earlier attempt (re-run of failed jobs)'); return true; }
      log('finish-run: the row was already finished on its own attempt; something else finished it');
      return false;
    }
    const retryable = typeof status !== 'number' || status >= 500;
    if (!retryable || i >= RETRY_DELAYS_MS.length) return false;
    await sleep(RETRY_DELAYS_MS[i]);
  }
}

// --- Session ---------------------------------------------------------------

// A GitHub Actions OIDC token for `audience`, from the runner's request URL and token.
export async function requestOidc({ requestUrl, requestToken, audience, fetchImpl = fetch }) {
  if (!requestUrl || !requestToken) throw new Error('OIDC is unavailable (needs permissions: id-token: write)');
  const u = new URL(requestUrl);
  u.searchParams.set('audience', audience);
  const res = await fetchImpl(u.href, {
    headers: { authorization: `bearer ${requestToken}`, accept: 'application/json' },
    signal: AbortSignal.timeout(TIMEOUT_MS),
  });
  if (res.status !== 200) throw new Error(`OIDC token request: HTTP ${res.status}`);
  let value;
  try { value = (await res.json())?.value; } catch { value = undefined; }
  if (typeof value !== 'string' || value.split('.').length !== 3) throw new Error('OIDC token response is malformed');
  return value;
}

// Exchanges the OIDC token for the run token. `mask` runs before the value is used anywhere.
export async function openSession({ id, oidcToken, call, mask }) {
  const res = await call('POST', `/api/agent/runs/${posInt(id, 'run id')}/session`, null, { oidc_token: oidcToken });
  if (res.status !== 200) throw new Error(`session: HTTP ${res.status}`);
  let token;
  try { token = (await res.json())?.run_token; } catch { token = undefined; }
  if (typeof token !== 'string' || !/^[A-Za-z0-9_-]{32,128}$/.test(token)) throw new Error('session response is malformed');
  mask(token);
  return token;
}

// --- Evidence ----------------------------------------------------------------

// What to do with an evidence response: 'write' (200), 'none' or 'fail'. With
// `strictNone`, only the server's 404 `no_evidence` (the session opened without evidence)
// counts as none; 409 `evidence_cleared` (reaper,
// "Delete my data"), an unknown run, no session or a finished run fails closed.
export async function evidenceDisposition(res, { strictNone }) {
  if (res.status === 200) return 'write';
  if (res.status !== 404) return 'fail';
  if (!strictNone) return 'none';
  let code;
  try { code = (await res.json())?.code; } catch { code = undefined; }
  return code === 'no_evidence' ? 'none' : 'fail';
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
  for (const l of lines) mask(l);
  return lines.size;
}

async function fetchEvidence({ path, token, out, strictNone, what }) {
  const res = await call('GET', path, token);
  const d = await evidenceDisposition(res, { strictNone });
  if (d === 'none') { console.log(`${what}: none for this run`); return; }
  if (d === 'fail') { console.log(`${what}: HTTP ${res.status}`); process.exit(1); }
  const text = await res.text();
  const ev = JSON.parse(text);
  const masked = maskEvidence(ev);
  fs.writeFileSync(out, text, { mode: 0o600 });
  console.log(`${what}: ${Array.isArray(ev.reports) ? ev.reports.length : 0} report(s), ${masked} line(s) masked`);
}

async function main() {
  const [cmd, ...rest] = process.argv.slice(2);
  const a = args(rest);
  switch (cmd) {
    case 'budget': {
      const res = await call('GET', '/api/agent/budget', envToken('AGENT_LEDGER_TOKEN'));
      if (res.status !== 200) { console.log(`budget: HTTP ${res.status}`); process.exit(1); }
      const b = await res.json();
      fs.writeFileSync(a.out, JSON.stringify(b));
      console.log(`budget: ${b.month} spent $${Number(b.spent_usd).toFixed(2)} (+$${Number(b.reserved_usd || 0).toFixed(2)} reserved) of $${Number(b.cap_usd).toFixed(2)}`);
      break;
    }
    case 'create-run': {
      const body = createRunBody({ issue: a.issue, label: a.label, model: a.model, ghRunId: a['gh-run-id'], ghAttempt: a['gh-attempt'] });
      const res = await call('POST', '/api/agent/runs', envToken('AGENT_LEDGER_TOKEN'), body);
      if (res.status !== 201) { console.log(`create-run: HTTP ${res.status}`); process.exit(1); }
      const id = posInt((await res.json()).id, 'run id');
      writeOutputs({ run_id: id, row_attempt: body.github_run_attempt });
      console.log(`create-run: id ${id} (attempt ${body.github_run_attempt})`);
      break;
    }
    case 'session': {
      const id = posInt(a.id, 'run id');
      const audience = oidcAudience();
      console.log(`session: OIDC audience ${audience}`);
      const oidc = await requestOidc({
        requestUrl: process.env.ACTIONS_ID_TOKEN_REQUEST_URL,
        requestToken: process.env.ACTIONS_ID_TOKEN_REQUEST_TOKEN,
        audience,
      });
      mask(oidc);
      const token = await openSession({ id, oidcToken: oidc, call, mask });
      writeOutputs({ run_token: token });
      console.log(`session: opened for run ${id}`);
      break;
    }
    case 'evidence': {
      const id = posInt(a.id, 'run id');
      await fetchEvidence({ path: `/api/agent/runs/${id}/evidence`, token: envToken('AGENT_RUN_TOKEN'), out: a.out, strictNone: false, what: 'evidence' });
      break;
    }
    case 'evidence-snapshot': {
      const id = posInt(a.id, 'run id');
      await fetchEvidence({ path: `/api/agent/runs/${id}/evidence-snapshot`, token: envToken('AGENT_LEDGER_TOKEN'), out: a.out, strictNone: true, what: 'evidence snapshot' });
      break;
    }
    case 'finish-run': {
      const body = JSON.parse(fs.readFileSync(a.body, 'utf8'));
      const ledger = envToken('AGENT_LEDGER_TOKEN');
      const ok = await finishRun({
        id: posInt(a.id, 'id'), body, rerun: a.rerun === 'true', call: (method, path, b) => call(method, path, ledger, b),
      });
      if (!ok) process.exit(1);
      break;
    }
    default:
      console.error('usage: api.mjs budget|create-run|session|evidence|evidence-snapshot|finish-run ...');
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
