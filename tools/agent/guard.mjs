#!/usr/bin/env node
// Publish-time checks on an agent's patch. Node built-ins only.
//
// CLI (prints only reason codes and counts, never paths or matched text):
//   guard.mjs precheck --patch <file>
//       Raw-patch shape check, fail closed: no binary, rename/copy, symlink/submodule
//       modes, .git* paths, or any line git's own text diff would not produce.
//   guard.mjs --patch <file> --label <l> [--evidence f] [--text f]... [--public-rev r] [--out f]
//       Advisory pass on a patch file (agent job).
//   guard.mjs staged --label <l> [--evidence f] [--text f]... [--public-rev r] [--out f]
//       Authoritative pass on git's own view of the index after `git apply --index`
//       (publish job). Run in the repo.
// Exit 0 = clean, 1 = rejected, 2 = usage or read error.
//
// findLeaks is a check against ACCIDENTAL disclosure (an agent pasting a log line, id or
// game name). It is not an adversarial control: base64, splitting or reversing defeat it,
// and a hijacked agent can exfiltrate over the network anyway (accepted risk in the spec).
import fs from 'node:fs';
import { execFileSync } from 'node:child_process';
import { pathToFileURL } from 'node:url';

const PROTECTED_PREFIXES = ['.github/', 'infra/', 'tools/agent/', '.claude/'];
const PROTECTED_BASENAMES = new Set(['claude.md', 'claude.local.md']);
const SPECIAL_BASENAMES = new Set(['.gitattributes', '.gitmodules']);
const DESIGN_PATH = /^docs\/superpowers\/specs\/[^/]+\.md$/;
const TEST_DECL = [
  /#\[\s*(tokio::|sqlx::|async_std::)?test\b/, // Rust test attributes
  /^\s*(test|it)(\.\w+)*\s*\(/, // test( it( it.each( test.skip(
];
const TEST_DISABLE = [/#\[\s*ignore\b/, /\b(it|test|describe)\.(skip|only|todo)\s*\(/, /^\s*x(it|test|describe)\s*\(/];
const OK_MODES = new Set(['100644', '100755']);
const HARDWARE = /captur|encod|overlay|hotkey|recorder|ffmpeg|ddagrab|gfxcapture|wasapi|audio/i;
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi;
const EXE = /[A-Za-z0-9_.+-]*[A-Za-z0-9_+-]\.exe\b/gi;
const IDENTITY_KEY = /game|exe|^(app|app_name|process|process_name|window|window_title|title|executable)$/i;
export const MIN_LEAK_LEN = 20; // log lines
export const MIN_FIELD_LEN = 8; // title, trigger, manifest strings
const MIN_STEM_LEN = 6;

// --- paths ---------------------------------------------------------------

function unquote(s) {
  // Git's C-style quoting: "a/q\"uote" with \\ \" \t \n and octal escapes.
  if (!s.startsWith('"')) return s;
  if (s.length < 2 || !s.endsWith('"')) throw new Error('bad quoting');
  const bytes = [];
  for (let i = 1; i < s.length - 1; i++) {
    const c = s[i];
    if (c !== '\\') { bytes.push(...Buffer.from(c, 'utf8')); continue; }
    const n = s[++i];
    if (/[0-7]/.test(n)) { bytes.push(parseInt(s.slice(i, i + 3), 8)); i += 2; continue; }
    bytes.push({ n: 10, t: 9, r: 13, '"': 34, '\\': 92, a: 7, b: 8, f: 12, v: 11 }[n] ?? n.charCodeAt(0));
  }
  return Buffer.from(bytes).toString('utf8');
}

function splitQuoted(rest) {
  // '"a/x" "b/y"' -> ['"a/x"', '"b/y"'], or null.
  const out = [];
  let i = 0;
  while (i < rest.length) {
    if (rest[i] !== '"') return null;
    let j = i + 1;
    while (j < rest.length && rest[j] !== '"') j += rest[j] === '\\' ? 2 : 1;
    if (j >= rest.length) return null;
    out.push(rest.slice(i, j + 1));
    i = j + 1;
    if (i < rest.length) { if (rest[i] !== ' ') return null; i++; }
  }
  return out.length === 2 ? out : null;
}

// "diff --git a/P b/P" with equal sides (we never allow renames). Returns P or null.
function headerPath(rest) {
  let a;
  let b;
  if (rest.startsWith('"')) {
    const q = splitQuoted(rest);
    if (!q) return null;
    try { a = unquote(q[0]); b = unquote(q[1]); } catch { return null; }
  } else {
    const len = (rest.length - 5) / 2;
    if (!Number.isInteger(len) || len <= 0) return null;
    a = rest.slice(0, len + 2);
    b = rest.slice(len + 3);
    if (rest[len + 2] !== ' ') return null;
  }
  if (!a.startsWith('a/') || !b.startsWith('b/') || a.slice(2) !== b.slice(2)) return null;
  return a.slice(2);
}

function pathProblems(p) {
  const out = [];
  const lower = String(p).toLowerCase();
  const comps = lower.split('/');
  if (!p || p.startsWith('/') || p.includes('\\') || comps.some((c) => c === '' || c === '.' || c === '..')
    || comps.some((c) => /[.\s]$/.test(c) || c.includes(':'))) out.push('bad_path');
  if (comps.includes('.git') || SPECIAL_BASENAMES.has(comps[comps.length - 1])) out.push('special_file');
  return out;
}

// --- patch parsing -------------------------------------------------------

export function parsePatch(text) {
  const files = [];
  let cur = null;
  let inHunk = false;
  for (const raw of String(text).split('\n')) {
    const line = raw.endsWith('\r') ? raw.slice(0, -1) : raw;
    if (line.startsWith('diff --git ')) {
      const rest = line.slice(11);
      let p = headerPath(rest);
      if (p === null) p = rest.replace(/^"?a\//, '').split(' b/')[0];
      cur = { path: p, status: 'modified', deletedLines: [], addedLines: [] };
      files.push(cur);
      inHunk = false;
      continue;
    }
    if (!cur) continue;
    if (!inHunk) {
      if (line.startsWith('new file mode ')) { cur.status = 'added'; cur.mode = line.slice(14).trim(); }
      else if (line.startsWith('deleted file mode ')) cur.status = 'deleted';
      else if (line.startsWith('new mode ')) cur.mode = line.slice(9).trim();
      else if (line.startsWith('+++ ') && line !== '+++ /dev/null') {
        try {
          const p = unquote(line.slice(4).replace(/\t$/, '')).replace(/^b\//, '');
          if (p) cur.path = p;
        } catch { /* keep header path */ }
      } else if (line.startsWith('@@')) inHunk = true;
      continue;
    }
    if (line.startsWith('@@')) continue;
    if (line.startsWith('-')) cur.deletedLines.push(line.slice(1));
    else if (line.startsWith('+')) cur.addedLines.push(line.slice(1));
  }
  return files;
}

// Shape check on the raw patch text. Anything unexpected is a rejection.
export function precheckPatch(text) {
  const out = new Set();
  const s = String(text);
  if (!s.startsWith('diff --git ')) return ['parse_error'];
  const lines = s.split('\n');
  if (lines[lines.length - 1] === '') lines.pop();
  let state = 'none';
  let path = null;
  const sidePath = (v, prefix) => {
    v = v.replace(/\t$/, ''); // git adds a TAB after names that contain spaces
    if (v === '/dev/null') return null;
    let u;
    try { u = unquote(v); } catch { return undefined; }
    return u.startsWith(prefix) ? u.slice(prefix.length) : undefined;
  };
  for (const raw of lines) {
    const line = raw.endsWith('\r') ? raw.slice(0, -1) : raw;
    if (line.startsWith('diff --git ')) {
      path = headerPath(line.slice(11));
      if (path === null) { out.add('parse_error'); state = 'header'; continue; }
      for (const r of pathProblems(path)) out.add(r);
      state = 'header';
      continue;
    }
    if (state === 'header') {
      let m;
      if (/^(GIT binary patch|Binary files )/.test(line)) out.add('binary');
      else if (/^(rename|copy) (from|to) /.test(line) || /^(dis)?similarity index /.test(line)) out.add('rename_or_copy');
      else if ((m = /^(new file mode|deleted file mode|old mode|new mode) (\d+)$/.exec(line))) {
        if (!OK_MODES.has(m[2])) out.add('special_file');
      } else if (/^index [0-9a-f]+\.\.[0-9a-f]+( \d+)?$/.test(line)) { /* ok */ }
      else if (line.startsWith('--- ')) {
        const p = sidePath(line.slice(4), 'a/');
        if (p === undefined || (p !== null && p !== path)) out.add('parse_error');
      } else if (line.startsWith('+++ ')) {
        const p = sidePath(line.slice(4), 'b/');
        if (p === undefined || (p !== null && p !== path)) out.add('parse_error');
      } else if (line.startsWith('@@ ')) state = 'hunk';
      else out.add('parse_error');
      continue;
    }
    if (state === 'hunk') {
      if (/^[ +-]/.test(line) || line.startsWith('@@ ') || line.startsWith('\\ No newline')) continue;
      out.add('parse_error');
      continue;
    }
    out.add('parse_error');
  }
  return [...out];
}

// --- checks --------------------------------------------------------------

export function checkDiff(files, label) {
  const out = [];
  const upkeep = label === 'agent:upkeep';
  for (const f of files || []) {
    const p = String(f?.path ?? '');
    const lower = p.toLowerCase();
    for (const r of pathProblems(p)) out.push(`${r}:${p}`);
    if (f?.mode !== undefined && !OK_MODES.has(String(f.mode))) out.push(`special_file:${p}`);
    if (label === 'agent:design' && !DESIGN_PATH.test(p)) out.push(`design_scope:${p}`);
    if (upkeep) continue;
    const base = lower.split('/').pop();
    if (PROTECTED_PREFIXES.some((d) => lower.startsWith(d)) || PROTECTED_BASENAMES.has(base)) out.push(`protected_path:${p}`);
    const deleted = Array.isArray(f?.deletedLines) ? f.deletedLines : [];
    if (deleted.some((l) => TEST_DECL.some((re) => re.test(String(l))))) out.push(`test_deleted:${p}`);
    const added = Array.isArray(f?.addedLines) ? f.addedLines : [];
    if (added.some((l) => TEST_DISABLE.some((re) => re.test(String(l))))) out.push(`test_disabled:${p}`);
  }
  return out;
}

// --- leak detection --------------------------------------------------------

const ENTITIES = { lt: '<', gt: '>', amp: '&', quot: '"', apos: "'", nbsp: ' ' };

function decodeEscapes(s) {
  // Source-literal escapes: \uXXXX \u{X} \xXX \" \' \\ \/ \` \n \r \t (single pass).
  return s.replace(/\\(u\{([0-9a-fA-F]{1,6})\}|u([0-9a-fA-F]{4})|x([0-9a-fA-F]{2})|["'\\/`nrt])/g, (m, all, b, u, x) => {
    const hex = b || u || x;
    if (hex) { try { return String.fromCodePoint(parseInt(hex, 16)); } catch { return m; } }
    return { n: ' ', r: ' ', t: ' ' }[all] ?? all;
  });
}

function decodeMarkup(s) {
  // How GitHub renders text: HTML entities decoded, markdown backslash escapes removed.
  return s
    .replace(/&(#x([0-9a-f]{1,6})|#(\d{1,7})|[a-z]+);/gi, (m, all, hx, dec) => {
      if (hx || dec) { try { return String.fromCodePoint(parseInt(hx || dec, hx ? 16 : 10)); } catch { return m; } }
      return ENTITIES[all.toLowerCase()] ?? m;
    })
    .replace(/\\([!-/:-@[-`{-~])/g, '$1');
}

// Zero-width characters and blockquote prefixes removed, whitespace collapsed, lower case.
export function basicNorm(s) {
  return String(s)
    .replace(/[​-‍⁠﻿]/g, '')
    .replace(/^[ \t]*(>[ \t]?)+/gm, '')
    .replace(/\s+/g, ' ')
    .trim()
    .toLowerCase();
}

export function textVariants(s) {
  const t = String(s);
  return [...new Set([t, decodeEscapes(t), decodeMarkup(t), decodeEscapes(decodeMarkup(t)), decodeMarkup(decodeEscapes(t))].map(basicNorm))];
}

function strings(node, out, key = '') {
  if (typeof node === 'string') { out.push([key, node]); return; }
  if (Array.isArray(node)) { for (const v of node) strings(v, out, key); return; }
  if (node && typeof node === 'object') for (const [k, v] of Object.entries(node)) strings(v, out, k);
}

// Needles from the evidence. `identity` needles (exe names, titles, game/app fields) are
// never treated as public even when the same string appears in the repo.
export function collectNeedles(evidence) {
  const needles = new Map(); // norm -> { kind, identity }
  const add = (kind, s, min, identity) => {
    const n = basicNorm(s);
    if (n.length < min) return;
    const prev = needles.get(n);
    if (!prev) needles.set(n, { kind, identity });
    else if (identity) prev.identity = true;
  };
  if (!evidence || typeof evidence !== 'object') return needles;
  const all = [];
  strings(evidence, all);
  if (typeof evidence.title === 'string') add('title', evidence.title, MIN_FIELD_LEN, true);
  for (const r of Array.isArray(evidence.reports) ? evidence.reports : []) {
    if (typeof r?.trigger === 'string') add('trigger', r.trigger, MIN_FIELD_LEN, false);
    for (const l of Array.isArray(r?.log_tail) ? r.log_tail : []) if (typeof l === 'string') add('log_line', l, MIN_LEAK_LEN, false);
    const m = [];
    strings(r?.manifest, m);
    for (const [k, v] of m) add('manifest', v, MIN_FIELD_LEN, IDENTITY_KEY.test(k));
  }
  for (const [, v] of all) {
    for (const exe of v.match(EXE) || []) {
      add('exe', exe, 5, true);
      const stem = exe.replace(/\.exe$/i, '');
      add('exe', stem, MIN_STEM_LEN, true);
    }
    for (const u of v.match(UUID) || []) add('uuid', u, 36, true);
  }
  return needles;
}

// Returns opaque descriptors ("log_line:3"), never the matched text. `isPublic(norm)` may
// drop non-identity needles that already appear in the public base tree.
export function findLeaks(texts, evidence, { isPublic } = {}) {
  const needles = collectNeedles(evidence);
  if (needles.size === 0) return [];
  const hay = (texts || []).flatMap((t) => textVariants(t));
  const out = [];
  let i = 0;
  for (const [n, meta] of needles) {
    if (hay.some((h) => h.includes(n)) && !(isPublic && !meta.identity && isPublic(n))) out.push(`${meta.kind}:${i}`);
    i++;
  }
  return out;
}

// The text an agent added: per file, its added lines joined, plus its path (deleted files excluded).
export function addedTexts(files) {
  const out = [];
  for (const f of files || []) {
    if (f.status === 'deleted') continue;
    out.push(f.path);
    if (f.addedLines?.length) out.push(f.addedLines.join('\n'));
  }
  return out;
}

export function needsHardwareCheck(paths) {
  return (paths || []).some((p) => !String(p).startsWith('docs/') && HARDWARE.test(String(p)));
}

// --- git views -------------------------------------------------------------

const GIT_OPTS = { encoding: 'utf8', maxBuffer: 256 * 1024 * 1024, stdio: ['pipe', 'pipe', 'pipe'] };
const SKIP_CORPUS = /(^|\/)(Cargo\.lock|package-lock\.json)$|\.csv$/;

// Public text of a commit (normalised variants), for isPublic.
export function publicCorpus(rev, run = execFileSync) {
  const tree = run('git', ['ls-tree', '-r', '-z', '-l', rev], GIT_OPTS).split('\0').filter(Boolean);
  const shas = [];
  for (const e of tree) {
    const m = /^(\d+) blob ([0-9a-f]+)\s+(\d+|-)\t(.*)$/s.exec(e);
    if (!m || m[1] === '120000' || SKIP_CORPUS.test(m[4]) || Number(m[3]) > 2_000_000) continue;
    shas.push(m[2]);
  }
  if (shas.length === 0) return () => false;
  const buf = run('git', ['cat-file', '--batch'], { ...GIT_OPTS, encoding: 'buffer', input: shas.join('\n') + '\n' });
  const parts = [];
  let i = 0;
  while (i < buf.length) {
    const nl = buf.indexOf(10, i);
    if (nl < 0) break;
    const size = Number(buf.subarray(i, nl).toString('utf8').split(' ')[2]);
    const blob = buf.subarray(nl + 1, nl + 1 + size);
    if (!blob.includes(0)) parts.push(blob.toString('utf8'));
    i = nl + 1 + size + 1;
  }
  const variants = textVariants(parts.join('\n'));
  return (n) => variants.some((v) => v.includes(n));
}

// git's own view of the staged change. Throws on anything unexpected (fail closed).
export function stagedView(run = execFileSync) {
  const git = (args) => run('git', ['-c', 'core.quotePath=true', ...args], GIT_OPTS);
  const ns = git(['diff', '--cached', '--name-status', '--no-renames', '-z']).split('\0');
  if (ns[ns.length - 1] === '') ns.pop();
  if (ns.length === 0 || ns.length % 2 !== 0) throw new Error('name-status shape');
  const status = new Map();
  for (let i = 0; i < ns.length; i += 2) {
    const st = { A: 'added', M: 'modified', D: 'deleted' }[ns[i]];
    if (!st) throw new Error('unexpected status');
    status.set(ns[i + 1], st);
  }
  const num = git(['diff', '--cached', '--numstat', '--no-renames', '-z']).split('\0').filter(Boolean);
  let binary = false;
  for (const rec of num) {
    const m = /^(\d+|-)\t(\d+|-)\t(.*)$/s.exec(rec);
    if (!m || !status.has(m[3])) throw new Error('numstat shape');
    if (m[1] === '-' || m[2] === '-') binary = true;
  }
  const diff = git(['diff', '--cached', '--no-renames', '--text', '-U0', '--no-color', '--no-ext-diff', '--no-textconv',
    '--src-prefix=a/', '--dst-prefix=b/']);
  const files = parsePatch(diff);
  if (files.length !== status.size) throw new Error('file count mismatch');
  for (const f of files) {
    const st = status.get(f.path);
    if (!st) throw new Error('path mismatch');
    if (f.status !== st) throw new Error('status mismatch');
  }
  return { files, binary };
}

// --- CLI -----------------------------------------------------------------

function main() {
  const argv = process.argv.slice(2);
  let mode = 'patch';
  if (argv[0] === 'precheck' || argv[0] === 'staged') mode = argv.shift();
  const texts = [];
  const a = {};
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--text') texts.push(argv[++i]);
    else if (argv[i].startsWith('--')) a[argv[i].slice(2)] = argv[++i];
  }
  if (mode === 'precheck') {
    let patch;
    try { patch = fs.readFileSync(a.patch, 'utf8'); } catch { console.error('guard: could not read patch'); process.exit(2); }
    const codes = precheckPatch(patch);
    console.log(`guard precheck: ok=${codes.length === 0} codes=[${codes.join(',')}]`);
    process.exit(codes.length === 0 ? 0 : 1);
  }
  if (!a.label || (mode === 'patch' && !a.patch)) {
    console.error('usage: guard.mjs [staged] --label <label> [--patch <file>] [--evidence <file>] [--text <file>]... [--public-rev <rev>] [--out <file>]');
    process.exit(2);
  }
  let evidence = null;
  const extra = [];
  let files;
  const shape = [];
  try {
    if (a.evidence && fs.existsSync(a.evidence)) evidence = JSON.parse(fs.readFileSync(a.evidence, 'utf8'));
    for (const t of texts) if (fs.existsSync(t)) extra.push(fs.readFileSync(t, 'utf8'));
  } catch {
    console.error('guard: could not read inputs');
    process.exit(2);
  }
  try {
    if (mode === 'staged') {
      const v = stagedView();
      files = v.files;
      if (v.binary) shape.push('binary');
    } else {
      const patch = fs.readFileSync(a.patch, 'utf8');
      shape.push(...precheckPatch(patch));
      files = parsePatch(patch);
    }
  } catch {
    files = [];
    shape.push('parse_error');
  }
  let isPublic;
  if (a['public-rev'] && evidence) {
    try { isPublic = publicCorpus(a['public-rev']); } catch { isPublic = undefined; } // fail closed: nothing is public
  }
  const diffCodes = [...new Set([...shape, ...checkDiff(files, a.label).map((r) => r.split(':')[0])])];
  const leaks = findLeaks([...addedTexts(files), ...extra], evidence, { isPublic });
  const result = {
    ok: files.length > 0 && diffCodes.length === 0 && leaks.length === 0,
    files: files.length,
    diff: diffCodes,
    leaks: leaks.length,
    hardware: needsHardwareCheck(files.map((f) => f.path)),
  };
  if (a.out) fs.writeFileSync(a.out, JSON.stringify(result));
  console.log(`guard: ok=${result.ok} files=${result.files} diff=[${diffCodes.join(',')}] leaks=${result.leaks} hardware=${result.hardware}`);
  process.exit(result.ok ? 0 : 1);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) main();
