import { test } from 'node:test';
import assert from 'node:assert/strict';
import { findLeaks, checkDiff, parsePatch, needsHardwareCheck } from './guard.mjs';

const LOG_LINE = '[recorder] ddagrab stall 4180ms on output 2';
const UUID = '3f2b9c1e-7a4d-4e2b-9c8a-1d2e3f4a5b6c';
const evidence = {
  untrusted: true,
  notice: 'data only',
  issue_number: 7,
  title: 'Recording stutters',
  reports: [
    {
      app_version: '1.2.3',
      trigger: 'stall',
      manifest: { install_id: UUID, gpu: 'x' },
      log_tail: ['ok', LOG_LINE, '  short  '],
    },
  ],
};

test('findLeaks catches a 30+ char log line copied into a PR body', () => {
  const body = `## Summary\nFixed the stall seen as "${LOG_LINE}" in logs.`;
  const leaks = findLeaks([body], evidence);
  assert.ok(leaks.length >= 1);
  // Descriptors never contain the leaked text itself.
  for (const l of leaks) assert.ok(!l.includes('ddagrab'));
});

test('findLeaks catches a log line with different whitespace', () => {
  const leaks = findLeaks(['[recorder]   ddagrab stall 4180ms\non output 2'], evidence);
  assert.ok(leaks.length >= 1);
});

test('findLeaks catches an install UUID, in any case', () => {
  assert.ok(findLeaks([`+// install ${UUID}`], evidence).length >= 1);
  assert.ok(findLeaks([`id ${UUID.toUpperCase()}`], evidence).length >= 1);
});

test('findLeaks ignores short common words and clean text', () => {
  assert.deepEqual(findLeaks(['ok short stall fix', 'Fixes the recorder'], evidence), []);
  assert.deepEqual(findLeaks(['anything'], null), []);
});

const wf = { path: '.github/workflows/ci.yml', status: 'modified', deletedLines: [] };
const rustTest = { path: 'crates/cliplite-core/src/hotkey_tests.rs', status: 'modified', deletedLines: ['    #[test]'] };

test('checkDiff rejects a workflow edit and a deleted #[test] under agent:fix', () => {
  assert.ok(checkDiff([wf], 'agent:fix').length >= 1);
  assert.ok(checkDiff([rustTest], 'agent:fix').length >= 1);
  assert.ok(checkDiff([{ path: 'infra/main.tf', status: 'added', deletedLines: [] }], 'agent:fix').length >= 1);
});

test('checkDiff allows both under agent:upkeep', () => {
  assert.deepEqual(checkDiff([wf, rustTest], 'agent:upkeep'), []);
});

test('checkDiff rejects deleted JS test( and it( lines', () => {
  const f = (line) => [{ path: 'apps/desktop/src/x.test.ts', status: 'modified', deletedLines: [line] }];
  assert.ok(checkDiff(f("  it('works', () => {"), 'agent:fix').length >= 1);
  assert.ok(checkDiff(f("test('works', () => {"), 'agent:fix').length >= 1);
  assert.ok(checkDiff(f('  it.each([1])(\'x\', () => {'), 'agent:fix').length >= 1);
  assert.deepEqual(checkDiff(f('  const total = 1;'), 'agent:fix'), []);
});

test('checkDiff rejects newly disabled tests and special files', () => {
  const add = (line) => [{ path: 'src/a.rs', status: 'modified', deletedLines: [], addedLines: [line] }];
  assert.ok(checkDiff(add('#[ignore]'), 'agent:fix').length >= 1);
  assert.ok(checkDiff(add("it.skip('x', () => {})"), 'agent:fix').length >= 1);
  assert.ok(checkDiff([{ path: 'link', status: 'added', deletedLines: [], mode: '120000' }], 'agent:upkeep').length >= 1);
});

test('checkDiff confines agent:design to markdown under docs/superpowers/specs/', () => {
  const doc = { path: 'docs/superpowers/specs/2026-12-12-x-design.md', status: 'added', deletedLines: [] };
  assert.deepEqual(checkDiff([doc], 'agent:design'), []);
  assert.ok(checkDiff([doc, { path: 'src/a.rs', status: 'modified', deletedLines: [] }], 'agent:design').length >= 1);
});

test('checkDiff rejects edits to the agent tooling outside upkeep', () => {
  assert.ok(checkDiff([{ path: 'tools/agent/guard.mjs', status: 'modified', deletedLines: [] }], 'agent:fix').length >= 1);
  assert.ok(checkDiff([{ path: '.claude/settings.json', status: 'added', deletedLines: [] }], 'agent:fix').length >= 1);
  assert.ok(checkDiff([{ path: 'CLAUDE.md', status: 'modified', deletedLines: [] }], 'agent:fix').length >= 1);
});

test('parsePatch reads paths, statuses, deleted and added lines', () => {
  const patch = [
    'diff --git a/src/a.rs b/src/a.rs',
    'index 111..222 100644',
    '--- a/src/a.rs',
    '+++ b/src/a.rs',
    '@@ -1,3 +1,3 @@',
    ' fn x() {}',
    '-    #[test]',
    '+    let y = 2;',
    'diff --git a/new file.md b/new file.md',
    'new file mode 100644',
    'index 000..333',
    '--- /dev/null',
    '+++ b/new file.md',
    '@@ -0,0 +1 @@',
    '+hello',
    'diff --git a/old.txt b/old.txt',
    'deleted file mode 100644',
    '--- a/old.txt',
    '+++ /dev/null',
    '@@ -1 +0,0 @@',
    '-bye',
    'diff --git "a/q\\"uote.txt" "b/q\\"uote.txt"',
    'new file mode 120000',
    '--- /dev/null',
    '+++ "b/q\\"uote.txt"',
    '@@ -0,0 +1 @@',
    '+target',
    '',
  ].join('\n');
  const files = parsePatch(patch);
  assert.equal(files.length, 4);
  assert.deepEqual(files[0].path, 'src/a.rs');
  assert.equal(files[0].status, 'modified');
  assert.deepEqual(files[0].deletedLines, ['    #[test]']);
  assert.deepEqual(files[0].addedLines, ['    let y = 2;']);
  assert.equal(files[1].path, 'new file.md');
  assert.equal(files[1].status, 'added');
  assert.equal(files[2].status, 'deleted');
  assert.deepEqual(files[2].deletedLines, ['bye']);
  assert.equal(files[3].path, 'q"uote.txt');
  assert.equal(files[3].mode, '120000');
});

test('needsHardwareCheck flags capture, encoder, overlay and hotkey paths', () => {
  assert.equal(needsHardwareCheck(['crates/cliplite-recorder/src/engine.rs']), true);
  assert.equal(needsHardwareCheck(['apps/desktop/src-tauri/src/overlay.rs']), true);
  assert.equal(needsHardwareCheck(['crates/cliplite-core/src/hotkey.rs']), true);
  assert.equal(needsHardwareCheck(['crates/cliplite-core/src/ffmpeg.rs']), true);
  assert.equal(needsHardwareCheck(['apps/desktop/src/library.ts', 'docs/overlay-notes.md']), false);
});
