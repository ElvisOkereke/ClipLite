#!/usr/bin/env node
// Thin client for the diagnostics API's /api/agent/* routes (Node 22 fetch, built-ins only).
// Each subcommand reads only the credential it needs. Response bodies are never printed.
//   api.mjs budget --out <file>                                  env AGENT_LEDGER_TOKEN
//   api.mjs create-run --issue n --label l --model m --gh-run-id r --gh-attempt a
//                                                                env AGENT_LEDGER_TOKEN
//       Opens the ledger row for this GitHub run attempt (label + ':rerun' from attempt 2).
//       Writes run_id, row_attempt and handoff_pub to GITHUB_OUTPUT.
//   api.mjs session --id n --handoff-pub k                       env ACTIONS_ID_TOKEN_REQUEST_URL/_TOKEN
//       Requests a GitHub OIDC token (audience DIAG_API_URL) and exchanges it for the run
//       token. Masks both, writes run_token and run_token_sealed to GITHUB_OUTPUT.
//   api.mjs evidence --id n --out <file>                         env AGENT_RUN_TOKEN, or
//                                                                env SEALED_RUN_TOKEN + AGENT_LEDGER_TOKEN
//       404 = no evidence (exit 0). Masks the evidence log lines.
//   api.mjs finish-run --id n --body <file>                      env AGENT_LEDGER_TOKEN
// All take DIAG_API_URL from the environment.
import fs from 'node:fs';
import crypto from 'node:crypto';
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

// Closes a row with outcome and pr_url only (the server meters spend itself). A 409 means
// the row was already finished: a "Re-run failed jobs" attempt reuses preflight's row, and
// its agent job cannot open a session on it, so nothing more was spent. That is success.
export async function finishRun({ id, body, call, log = console.log }) {
  const res = await call('POST', `/api/agent/runs/${id}/finish`, body);
  log(`finish-run: HTTP ${res.status} outcome=${body.outcome}`);
  if (res.status >= 200 && res.status < 300) return true;
  if (res.status === 409) { log('finish-run: the row was already finished (re-run of failed jobs)'); return true; }
  return false;
}

// --- Run-token handoff to the publish job -------------------------------
//
// The publish job needs the run token for its authoritative evidence fetch, but a masked
// value in a job output is dropped, and the token should not sit in GitHub's job-output
// store in the clear. So the agent job seals it to an X25519 public key that preflight
// derives from the ledger token and the row id. Only jobs holding the ledger token
// (preflight, publish) can derive the private key; the agent job never sees it.

const PKCS8_X25519 = Buffer.from('302e020100300506032b656e04220420', 'hex');
const SPKI_X25519 = Buffer.from('302a300506032b656e032100', 'hex');
const SEAL_AAD = Buffer.from('cliplite-agent-run-token-v1');

function b64u(buf) { return Buffer.from(buf).toString('base64url'); }

function privateFromRaw(raw) {
  return crypto.createPrivateKey({ key: Buffer.concat([PKCS8_X25519, raw]), format: 'der', type: 'pkcs8' });
}

function rawPublic(key) {
  return crypto.createPublicKey(key).export({ format: 'der', type: 'spki' }).subarray(SPKI_X25519.length);
}

function publicFromB64(s) {
  const raw = Buffer.from(String(s || ''), 'base64url');
  if (raw.length !== 32) throw new Error('handoff key is malformed');
  return crypto.createPublicKey({ key: Buffer.concat([SPKI_X25519, raw]), format: 'der', type: 'spki' });
}

export function handoffKey(ledgerToken, rowId) {
  if (!ledgerToken) throw new Error('ledger token missing');
  const raw = Buffer.from(crypto.hkdfSync('sha256', ledgerToken, 'cliplite-agent-handoff-v1', `row:${posInt(rowId, 'run id')}`, 32));
  const privateKey = privateFromRaw(raw);
  return { privateKey, publicB64: b64u(rawPublic(privateKey)) };
}

function aeadKey(shared, epkRaw) {
  return Buffer.from(crypto.hkdfSync('sha256', shared, epkRaw, 'cliplite-agent-seal-v1', 32));
}

export function seal(plaintext, publicB64) {
  const pub = publicFromB64(publicB64);
  const eph = crypto.generateKeyPairSync('x25519');
  const epkRaw = rawPublic(eph.privateKey);
  const key = aeadKey(crypto.diffieHellman({ privateKey: eph.privateKey, publicKey: pub }), epkRaw);
  const iv = crypto.randomBytes(12);
  const c = crypto.createCipheriv('aes-256-gcm', key, iv);
  c.setAAD(SEAL_AAD);
  const ct = Buffer.concat([c.update(String(plaintext), 'utf8'), c.final()]);
  return b64u(Buffer.concat([epkRaw, iv, c.getAuthTag(), ct]));
}

export function unseal(sealed, privateKey) {
  const buf = Buffer.from(String(sealed || ''), 'base64url');
  if (buf.length < 32 + 12 + 16 + 1) throw new Error('sealed token is malformed');
  const epkRaw = buf.subarray(0, 32);
  const key = aeadKey(crypto.diffieHellman({ privateKey, publicKey: publicFromB64(b64u(epkRaw)) }), epkRaw);
  const d = crypto.createDecipheriv('aes-256-gcm', key, buf.subarray(32, 44));
  d.setAAD(SEAL_AAD);
  d.setAuthTag(buf.subarray(44, 60));
  try {
    return Buffer.concat([d.update(buf.subarray(60)), d.final()]).toString('utf8');
  } catch {
    throw new Error('sealed token does not open');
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

const mask = (v) => process.stdout.write(`::add-mask::${v}\n`);

// --- Evidence ----------------------------------------------------------------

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

function runTokenFromEnv(id) {
  if ((process.env.AGENT_RUN_TOKEN || '').trim()) return envToken('AGENT_RUN_TOKEN');
  const sealed = envToken('SEALED_RUN_TOKEN');
  const t = unseal(sealed, handoffKey(envToken('AGENT_LEDGER_TOKEN'), id).privateKey);
  mask(t);
  return t;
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
      const ledger = envToken('AGENT_LEDGER_TOKEN');
      const body = createRunBody({ issue: a.issue, label: a.label, model: a.model, ghRunId: a['gh-run-id'], ghAttempt: a['gh-attempt'] });
      const res = await call('POST', '/api/agent/runs', ledger, body);
      if (res.status !== 201) { console.log(`create-run: HTTP ${res.status}`); process.exit(1); }
      const id = posInt((await res.json()).id, 'run id');
      writeOutputs({ run_id: id, row_attempt: body.github_run_attempt, handoff_pub: handoffKey(ledger, id).publicB64 });
      console.log(`create-run: id ${id} (attempt ${body.github_run_attempt})`);
      break;
    }
    case 'session': {
      const id = posInt(a.id, 'run id');
      publicFromB64(a['handoff-pub']); // fail before spending the one session on a bad key
      const oidc = await requestOidc({
        requestUrl: process.env.ACTIONS_ID_TOKEN_REQUEST_URL,
        requestToken: process.env.ACTIONS_ID_TOKEN_REQUEST_TOKEN,
        audience: apiBase(),
      });
      mask(oidc);
      const token = await openSession({ id, oidcToken: oidc, call, mask });
      writeOutputs({ run_token: token, run_token_sealed: seal(token, a['handoff-pub']) });
      console.log(`session: opened for run ${id}`);
      break;
    }
    case 'evidence': {
      const id = posInt(a.id, 'run id');
      const res = await call('GET', `/api/agent/runs/${id}/evidence`, runTokenFromEnv(id));
      if (res.status === 404) { console.log('evidence: none for this issue'); break; }
      if (res.status !== 200) { console.log(`evidence: HTTP ${res.status}`); process.exit(1); }
      const text = await res.text();
      const ev = JSON.parse(text);
      const masked = maskEvidence(ev);
      fs.writeFileSync(a.out, text, { mode: 0o600 });
      console.log(`evidence: ${Array.isArray(ev.reports) ? ev.reports.length : 0} report(s), ${masked} line(s) masked`);
      break;
    }
    case 'finish-run': {
      const body = JSON.parse(fs.readFileSync(a.body, 'utf8'));
      const ledger = envToken('AGENT_LEDGER_TOKEN');
      const ok = await finishRun({ id: posInt(a.id, 'id'), body, call: (method, path, b) => call(method, path, ledger, b) });
      if (!ok) process.exit(1);
      break;
    }
    default:
      console.error('usage: api.mjs budget|create-run|session|evidence|finish-run ...');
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
