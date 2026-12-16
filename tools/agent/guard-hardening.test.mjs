// Leak checks on raw and rendered text, added-lines-only scanning, and git's own view of
// the patch (task 7 fix round 1).
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { findLeaks, checkDiff, parsePatch, precheckPatch, addedTexts, stagedView } from './guard.mjs';
import { sanitizeNotes, buildPrBody } from './compose.mjs';

const SCRUBBED = 'sent <id> to @encoder ![frame] after 4180ms stall';
const ev = {
  title: 'Stutter while recording VALORANT-Win64-Shipping.exe',
  reports: [{
    trigger: 'stalls over threshold in capture loop',
    manifest: {
      system: { gpus: [{ name: 'NVIDIA GeForce RTX 4070 Laptop' }], encoder_used: 'h264_nvenc' },
      settings: { game: 'VALORANT' },
      fingerprint_inputs: { error_template: 'failed to open device <n> with code <n>' },
    },
    log_tail: [SCRUBBED, 'WARN path "C:\\Games\\x" not writable by recorder'],
  }],
};

// --- C1 ----------------------------------------------------------------------

test('C1: an evidence line with <id>, @ and ![ pasted into the notes is caught in the raw notes', () => {
  const raw = `I saw ${SCRUBBED} in the logs.`;
  assert.ok(findLeaks([raw], ev).length >= 1);
});

test('C1: the escaped PR body alone is still caught once entities and zero-width spaces are decoded', () => {
  const line = 'sent <id> to @encoder after 4180ms stall';
  const ev2 = { reports: [{ log_tail: [line] }] };
  const notes = sanitizeNotes(`Root cause: ${line}.`);
  assert.ok(!notes.includes('<id>') && !notes.includes('@encoder'), 'precondition: notes are escaped');
  const body = buildPrBody({ template: '<!-- agent:summary -->', issue: 1, kind: 'fix', notes, files: [] });
  assert.ok(findLeaks([body], ev2).length >= 1);
});

test('C1: a line the agent wrapped across two quoted lines is still caught', () => {
  const ev2 = { reports: [{ log_tail: ['sent <id> to the encoder after 4180ms stall'] }] };
  assert.ok(findLeaks(['> sent &lt;id&gt; to the encoder\n> after 4180ms stall'], ev2).length >= 1);
});

// --- I2 ----------------------------------------------------------------------

test('I2: a log line pasted into a Rust string literal with escaped quotes is caught', () => {
  const added = 'assert_eq!(msg, "WARN path \\"C:\\\\Games\\\\x\\" not writable by recorder");';
  assert.ok(findLeaks([added], ev).length >= 1);
});

test('I2: \\u00XX escapes are decoded before matching', () => {
  const added = 'let s = "WARN path \\u0022C:\\\\Games\\\\x\\u0022 not writable by recorder";';
  assert.ok(findLeaks([added], ev).length >= 1);
});

test('I2: an exe name in a test name is caught, even when the repo already contains it', () => {
  const t = "it('handles VALORANT-Win64-Shipping.exe stalls', () => {})";
  assert.ok(findLeaks([t], ev).length >= 1);
  assert.ok(findLeaks([t], ev, { isPublic: () => true }).length >= 1, 'identity needles are never public');
  assert.ok(findLeaks(['// regression for VALORANT-Win64-Shipping'], ev).length >= 1, 'exe stem');
});

test('I2: title, trigger and manifest strings of 8+ chars are needles', () => {
  assert.ok(findLeaks(['Fixes stalls over threshold in capture loop'], ev).length >= 1, 'trigger');
  assert.ok(findLeaks(['Seen on NVIDIA GeForce RTX 4070 Laptop'], ev).length >= 1, 'gpu name');
  assert.ok(findLeaks(['game is valorant here'], ev).length >= 1, 'settings.game');
  assert.ok(findLeaks(['failed to open device <n> with code <n>'], ev).length >= 1, 'fingerprint_inputs.error_template');
  assert.ok(findLeaks(['title: stutter while recording valorant-win64-shipping.exe'], ev).length >= 1, 'title');
});

test('I2: non-identity needles already public in the repo are dropped', () => {
  assert.ok(findLeaks(['use h264_nvenc by default'], ev).length >= 1);
  assert.deepEqual(findLeaks(['use h264_nvenc by default'], ev, { isPublic: (n) => n === 'h264_nvenc' }), []);
});

// --- I3 ----------------------------------------------------------------------

test('I3: only added lines are scanned; a fix next to an existing matching log statement is clean', () => {
  const patch = [
    'diff --git a/src/rec.rs b/src/rec.rs',
    'index 1111111..2222222 100644',
    '--- a/src/rec.rs',
    '+++ b/src/rec.rs',
    '@@ -1,3 +1,2 @@',
    ` warn!("${SCRUBBED}");`,
    '-    let timeout = 10;',
    '+    let timeout = 20;',
    `-    // old: ${SCRUBBED}`,
    '',
  ].join('\n');
  assert.deepEqual(findLeaks(addedTexts(parsePatch(patch)), ev), []);
  const bad = patch.replace('+    let timeout = 20;', `+    let s = "${SCRUBBED}";`);
  assert.ok(findLeaks(addedTexts(parsePatch(bad)), ev).length >= 1);
});

// --- I4 ----------------------------------------------------------------------

const okPatch = [
  'diff --git a/src/a.rs b/src/a.rs',
  'index 1111111..2222222 100644',
  '--- a/src/a.rs',
  '+++ b/src/a.rs',
  '@@ -1 +1 @@',
  '-a',
  '+b',
  '\\ No newline at end of file',
  'diff --git a/src/new.rs b/src/new.rs',
  'new file mode 100644',
  'index 0000000..3333333',
  '--- /dev/null',
  '+++ b/src/new.rs',
  '@@ -0,0 +1 @@',
  '+x',
  '',
].join('\n');

test('I4: precheck accepts a plain text patch', () => {
  assert.deepEqual(precheckPatch(okPatch), []);
});

test('I4: precheck rejects binary patches', () => {
  const bin = 'diff --git a/x.bin b/x.bin\nnew file mode 100644\nindex 0000000..1111111\nGIT binary patch\nliteral 3\nKcmZ\n\n';
  assert.ok(precheckPatch(bin).includes('binary'));
  const bf = 'diff --git a/x.bin b/x.bin\nindex 1111111..2222222 100644\nBinary files a/x.bin and b/x.bin differ\n';
  assert.ok(precheckPatch(bf).includes('binary'));
});

test('I4: precheck rejects renames, copies and similarity headers', () => {
  assert.ok(precheckPatch('diff --git a/a.rs b/a.rs\nsimilarity index 90%\nrename from a.rs\nrename to b.rs\n').includes('rename_or_copy'));
  assert.ok(precheckPatch('diff --git a/a.rs b/a.rs\ncopy from a.rs\ncopy to b.rs\n').includes('rename_or_copy'));
});

test('I4: precheck rejects mismatched names (deletion path spoofing)', () => {
  const spoof = 'diff --git a/foo b/infra/main.tf\ndeleted file mode 100644\nindex 1111111..0000000\n--- a/infra/main.tf\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n';
  assert.ok(precheckPatch(spoof).includes('parse_error'));
  const spoof2 = 'diff --git a/foo b/foo\ndeleted file mode 100644\n--- a/infra/main.tf\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n';
  assert.ok(precheckPatch(spoof2).includes('parse_error'));
});

test('I4: precheck rejects symlink and submodule modes, including mode changes', () => {
  for (const m of ['new file mode 120000', 'new mode 120000', 'new file mode 160000', 'old mode 120000']) {
    assert.ok(precheckPatch(`diff --git a/l b/l\n${m}\n`).includes('special_file'), m);
  }
});

test('I4: precheck rejects .gitattributes, .gitmodules and .git/ paths in any case', () => {
  for (const path of ['.gitattributes', 'sub/.gitmodules', '.git/hooks/pre-commit', 'x/.GIT/config', '.GitAttributes']) {
    const p = `diff --git a/${path} b/${path}\nnew file mode 100644\nindex 0000000..1111111\n--- /dev/null\n+++ b/${path}\n@@ -0,0 +1 @@\n+x\n`;
    assert.ok(precheckPatch(p).includes('special_file'), path);
  }
});

test('I4: precheck fails closed on unexpected lines', () => {
  assert.ok(precheckPatch('hello\n').includes('parse_error'));
  assert.ok(precheckPatch(okPatch.replace('index 1111111..2222222 100644', 'weird header')).includes('parse_error'));
  assert.ok(precheckPatch(okPatch.replace('+b', 'b-without-prefix')).includes('parse_error'));
});

test('I4: protected prefixes are case-insensitive; special and odd paths are rejected', () => {
  for (const p of ['.GitHub/workflows/x.yml', 'INFRA/main.tf', 'Tools/Agent/guard.mjs', 'sub/Claude.md']) {
    assert.ok(checkDiff([{ path: p, status: 'modified', deletedLines: [] }], 'agent:fix').length >= 1, p);
  }
  assert.ok(checkDiff([{ path: 'a/.gitattributes', status: 'added', deletedLines: [] }], 'agent:upkeep').length >= 1);
  assert.ok(checkDiff([{ path: 'bad:name.rs', status: 'added', deletedLines: [] }], 'agent:fix').length >= 1);
  assert.ok(checkDiff([{ path: 'dir./a.rs', status: 'added', deletedLines: [] }], 'agent:fix').length >= 1);
});

function fakeGit(map) {
  return (cmd, args) => {
    const key = args.find((a) => ['--name-status', '--numstat', '-U0'].includes(a));
    if (!(key in map)) throw new Error('unexpected git call');
    return map[key];
  };
}

test('I4: stagedView takes paths and lines from git (name-status, numstat, -U0)', () => {
  const v = stagedView(fakeGit({
    '--name-status': 'M\0src/a_tests.rs\0A\0src/new.rs\0',
    '--numstat': '0\t1\tsrc/a_tests.rs\0' + '1\t0\tsrc/new.rs\0',
    '-U0': 'diff --git a/src/a_tests.rs b/src/a_tests.rs\nindex 1..2 100644\n--- a/src/a_tests.rs\n+++ b/src/a_tests.rs\n@@ -3 +2,0 @@\n-    #[test]\n'
      + 'diff --git a/src/new.rs b/src/new.rs\nnew file mode 100644\nindex 0..3\n--- /dev/null\n+++ b/src/new.rs\n@@ -0,0 +1 @@\n+x\n',
  }));
  assert.equal(v.binary, false);
  assert.equal(v.files.length, 2);
  assert.ok(checkDiff(v.files, 'agent:fix').some((r) => r.startsWith('test_deleted')));
});

test('I4: stagedView flags binary entries and fails closed on surprises', () => {
  const v = stagedView(fakeGit({
    '--name-status': 'A\0x.png\0',
    '--numstat': '-\t-\tx.png\0',
    '-U0': 'diff --git a/x.png b/x.png\nnew file mode 100644\nindex 0..3\nBinary files /dev/null and b/x.png differ\n',
  }));
  assert.equal(v.binary, true);
  // rename status
  assert.throws(() => stagedView(fakeGit({ '--name-status': 'R100\0a\0b\0', '--numstat': '', '-U0': '' })));
  // diff path differs from name-status
  assert.throws(() => stagedView(fakeGit({
    '--name-status': 'M\0src/a.rs\0',
    '--numstat': '1\t1\tsrc/a.rs\0',
    '-U0': 'diff --git a/src/other.rs b/src/other.rs\nindex 1..2 100644\n--- a/src/other.rs\n+++ b/src/other.rs\n@@ -1 +1 @@\n-a\n+b\n',
  })));
  // nothing staged
  assert.throws(() => stagedView(fakeGit({ '--name-status': '', '--numstat': '', '-U0': '' })));
});

test('I4: stagedView on a real repo after git apply --index', async () => {
  const { execFileSync } = await import('node:child_process');
  const fs = await import('node:fs');
  const os = await import('node:os');
  const path = await import('node:path');
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'guard-'));
  const git = (...a) => execFileSync('git', ['-c', 'core.autocrlf=false', '-c', 'user.name=t', '-c', 'user.email=t@t', ...a], { cwd: dir, encoding: 'utf8' });
  try {
    git('init', '-q');
    fs.mkdirSync(path.join(dir, 'src'));
    fs.writeFileSync(path.join(dir, 'src', 'a.rs'), '#[test]\nfn t() {}\nfn keep() {}\n');
    git('add', '-A');
    git('commit', '-qm', 'base');
    fs.writeFileSync(path.join(dir, 'src', 'a.rs'), 'fn keep() {}\n');
    fs.writeFileSync(path.join(dir, 'src', 'b c.rs'), 'fn new() {}\n');
    git('add', '-A');
    const v = stagedView((cmd, args, opts) => execFileSync(cmd, args, { ...opts, cwd: dir }));
    assert.deepEqual(v.files.map((f) => [f.path, f.status]).sort(), [['src/a.rs', 'modified'], ['src/b c.rs', 'added']]);
    assert.ok(checkDiff(v.files, 'agent:fix').some((r) => r.startsWith('test_deleted')));
    // The agent job's own patch format passes the shape check.
    const patch = git('diff', '--cached', '--no-renames', '--full-index', 'HEAD');
    assert.deepEqual(precheckPatch(patch), []);
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
