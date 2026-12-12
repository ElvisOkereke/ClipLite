#!/usr/bin/env node
// Publish-time checks on an agent's patch. Node built-ins only.
// CLI: guard.mjs --patch <file> --label <agent:x> [--evidence <file>] [--text <file>]...
// Prints only reason codes and counts, never paths or matched text (either could carry evidence).
// Exit 0 = clean, 1 = rejected, 2 = usage or read error.
import fs from 'node:fs';
import { pathToFileURL } from 'node:url';

const PROTECTED = ['.github/', 'infra/', 'tools/agent/', '.claude/'];
const PROTECTED_FILES = new Set(['CLAUDE.md']);
const DESIGN_PATH = /^docs\/superpowers\/specs\/[^/]+\.md$/;
const TEST_DECL = [
  /#\[\s*(tokio::|sqlx::|async_std::)?test\b/, // Rust test attributes
  /^\s*(test|it)(\.\w+)*\s*\(/, // test( it( it.each( test.skip(
];
const TEST_DISABLE = [/#\[\s*ignore\b/, /\b(it|test|describe)\.(skip|only|todo)\s*\(/, /^\s*x(it|test|describe)\s*\(/];
const SPECIAL_MODES = new Set(['120000', '160000']); // symlink, submodule
const HARDWARE = /captur|encod|overlay|hotkey|recorder|ffmpeg|ddagrab|gfxcapture|wasapi|audio/i;
const UUID = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi;
export const MIN_LEAK_LEN = 20;

// --- patch parsing -------------------------------------------------------

function unquote(s) {
  // Git's C-style quoting: "a/q\"uote" with \\ \" \t \n and octal escapes.
  if (!s.startsWith('"')) return s;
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

function headerPath(rest) {
  // "a/P b/P" (no renames, so both sides are equal) or quoted '"a/P" "b/P"'.
  if (rest.startsWith('"')) {
    let i = 1;
    while (i < rest.length && !(rest[i] === '"' && rest[i - 1] !== '\\')) i++;
    return unquote(rest.slice(0, i + 1)).replace(/^a\//, '');
  }
  const len = (rest.length - 5) / 2;
  if (Number.isInteger(len) && len > 0) return rest.slice(2, 2 + len);
  return rest.replace(/^a\//, '').split(' b/')[0];
}

export function parsePatch(text) {
  const files = [];
  let cur = null;
  let inHunk = false;
  for (const raw of String(text).split('\n')) {
    const line = raw.endsWith('\r') ? raw.slice(0, -1) : raw;
    if (line.startsWith('diff --git ')) {
      cur = { path: headerPath(line.slice(11)), status: 'modified', deletedLines: [], addedLines: [] };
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
        const p = unquote(line.slice(4)).replace(/^b\//, '');
        if (p) cur.path = p;
      } else if (line.startsWith('@@')) inHunk = true;
      continue;
    }
    if (line.startsWith('@@')) continue;
    if (line.startsWith('-')) cur.deletedLines.push(line.slice(1));
    else if (line.startsWith('+')) cur.addedLines.push(line.slice(1));
  }
  return files;
}

// --- checks --------------------------------------------------------------

export function checkDiff(files, label) {
  const out = [];
  const upkeep = label === 'agent:upkeep';
  for (const f of files || []) {
    const p = String(f?.path ?? '');
    if (!p || p.startsWith('/') || p.split('/').includes('..') || p.startsWith('.git/')) out.push(`bad_path:${p}`);
    if (SPECIAL_MODES.has(String(f?.mode ?? ''))) out.push(`special_file:${p}`);
    if (label === 'agent:design' && !DESIGN_PATH.test(p)) out.push(`design_scope:${p}`);
    if (upkeep) continue;
    if (PROTECTED.some((d) => p.startsWith(d)) || PROTECTED_FILES.has(p)) out.push(`protected_path:${p}`);
    const deleted = Array.isArray(f?.deletedLines) ? f.deletedLines : [];
    if (deleted.some((l) => TEST_DECL.some((re) => re.test(String(l))))) out.push(`test_deleted:${p}`);
    const added = Array.isArray(f?.addedLines) ? f.addedLines : [];
    if (added.some((l) => TEST_DISABLE.some((re) => re.test(String(l))))) out.push(`test_disabled:${p}`);
  }
  return out;
}

const norm = (s) => String(s).replace(/\s+/g, ' ').trim();

function collectLogLines(node, out) {
  if (Array.isArray(node)) { for (const v of node) collectLogLines(v, out); return; }
  if (!node || typeof node !== 'object') return;
  for (const [k, v] of Object.entries(node)) {
    if (k === 'log_tail' && Array.isArray(v)) {
      for (const l of v) if (typeof l === 'string') out.push(norm(l));
    } else collectLogLines(v, out);
  }
}

// Returns opaque descriptors ("log_line:3", "uuid:0"), never the matched text.
export function findLeaks(texts, evidence) {
  if (!evidence || typeof evidence !== 'object') return [];
  const lines = [];
  collectLogLines(evidence, lines);
  const needles = [...new Set(lines.filter((l) => l.length >= MIN_LEAK_LEN))];
  const uuids = [...new Set((JSON.stringify(evidence).match(UUID) || []).map((u) => u.toLowerCase()))];
  const hay = (texts || []).map((t) => norm(t));
  const hayLower = hay.map((t) => t.toLowerCase());
  const out = [];
  needles.forEach((n, i) => { if (hay.some((t) => t.includes(n))) out.push(`log_line:${i}`); });
  uuids.forEach((u, i) => { if (hayLower.some((t) => t.includes(u))) out.push(`uuid:${i}`); });
  return out;
}

export function needsHardwareCheck(paths) {
  return (paths || []).some((p) => !String(p).startsWith('docs/') && HARDWARE.test(String(p)));
}

// --- CLI -----------------------------------------------------------------

function main() {
  const argv = process.argv.slice(2);
  const texts = [];
  const a = {};
  for (let i = 0; i < argv.length; i++) {
    if (argv[i] === '--text') texts.push(argv[++i]);
    else if (argv[i].startsWith('--')) a[argv[i].slice(2)] = argv[++i];
  }
  if (!a.patch || !a.label) { console.error('usage: guard.mjs --patch <file> --label <label> [--evidence <file>] [--text <file>]...'); process.exit(2); }
  let patch;
  let evidence = null;
  const extra = [];
  try {
    patch = fs.readFileSync(a.patch, 'utf8');
    if (a.evidence && fs.existsSync(a.evidence)) evidence = JSON.parse(fs.readFileSync(a.evidence, 'utf8'));
    for (const t of texts) if (fs.existsSync(t)) extra.push(fs.readFileSync(t, 'utf8'));
  } catch {
    console.error('guard: could not read inputs');
    process.exit(2);
  }
  const files = parsePatch(patch);
  const diffCodes = [...new Set(checkDiff(files, a.label).map((r) => r.split(':')[0]))];
  const leaks = findLeaks([patch, ...extra, files.map((f) => f.path).join('\n')], evidence);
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
