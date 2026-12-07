# Library-first UI (Graphite) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the recorder-page UI with a library-first window: a top capture bar, a clip grid with previews, a detail panel with trim, clip actions, a settings side panel, the Graphite visual system, and per-clip source app.

**Architecture:** The Rust side gains a richer library: a migrated SQLite schema plus commands for rename, favorite, recycle, reveal, copy-to-clipboard, storage, and capturing the foreground source app. The React side is rebuilt around an app shell (TopBar + LibraryView + SettingsSheet) on a hand-written token stylesheet, with Radix primitives for menus, dialogs, tooltips and toasts. Pure logic lives in small tested TS modules (`library.ts`, `format.ts`) and pure Rust functions.

**Tech Stack:** Tauri v2, Rust (rusqlite, windows 0.58, `trash` crate), React 18 + TypeScript, Radix UI primitives, `@fontsource/*` (bundled fonts), vitest.

**Spec:** `docs/superpowers/specs/2026-12-06-library-first-ui-design.md` (read §2 Goals, §4 Anti-goals and §7a Detailed behaviour in full). Mockup: `.superpowers/mockups/cliplite-library.html` (Graphite).

## Global Constraints

- Graphite tokens, verbatim from spec goal 9:
  - colors: bg `#121417`, panel `#181b20`, raised `#20242b`, line `#2a2f38`, fg `#e6e8ec`, muted `#8a919e`, accent `#4cc9f0`, accent-ink `#062431`, rec `#ef4444`, live `#22c55e`
  - fonts: Space Grotesk (display), Inter (body), JetBrains Mono (numbers and key caps), all bundled offline via `@fontsource`. No Google Fonts URLs.
- Dark-only app. No light theme.
- No regressions: recording, pause/resume, audio selection (including `autoSelectPlan` persistence), replay buffer, hotkeys and the `HotkeyRecorder`, export, tray, settings persistence.
- Asset scope stays limited to thumbnails plus the configured output folders, as on `phase1/hardening`. Never widen it.
- No `window.confirm`, `alert` or `prompt`. Confirmations are in-app Radix Dialogs.
- Window: default 1280×800, minimum 960×600.
- Two-process isolation stays. No FFmpeg or WASAPI work in the Tauri process beyond the existing ffprobe/thumbnail subprocesses.
- The owner may be gaming: never run the app, `tauri dev`, the HIL kit, or anything that opens windows or injects input.
- Verify with:
  - `cargo build --workspace` with `RUSTFLAGS=-Dwarnings`, then `cargo test --workspace`. Use `CARGO_TARGET_DIR=target/ui` if `target/debug` is locked by the owner's running app.
  - In `apps/desktop`: `npm run typecheck`, `npm test`, `npm run build`.
- Pin new npm dependencies to exact versions.
- Commits end with a blank line, then `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- No personal info (usernames, machine names, device names) in fixtures or docs.

## Review Focus

1. **A file open in a `<video>` (or another program) when renaming or deleting:** the UI releases its own video first. If Windows still reports the file in use, the user sees "The file is open in another program. Close it and try again.", and nothing is lost. (Test: T1 `rename_reports_in_use` maps the in-use OS error to that message; T4 panel clears `src` before calling rename or delete.)
2. **Clips saved near midnight:** `created_at` is stored as UTC (`datetime('now')`), but "Today" and "Yesterday" and the card time are local. (Test: T4 `groupByDay` with a UTC timestamp that falls on the previous local day.)
3. **Old library DB from before this change:** opens without error. Rows get `kind` inferred, `app` NULL, `favorite` 0 and `title` NULL. Migrating twice is a no-op. (Test: T1 `migrates_old_schema_idempotently`.)
4. **Clip file deleted outside the app, or a folder no longer in the asset scope:** the card shows "File missing" with "Remove from library", or the thumbnail with "Preview unavailable". No broken-image icons and no crash. (Test: T1 `get_clips_marks_missing`; T4 card renders the missing state from `missing: true`.)
5. **Saving settings while the buffer or a recording runs:** settings apply exactly as today, through `save_settings` then `apply_capture_settings` / `apply_hotkeys` only when changed. The recording is not interrupted. (Test: T5 keeps the existing `hotkeysChanged` gate and adds `captureChanged(old,new)` with tests. Manual check in spec §8.)

---

### Task 1: Library data layer and clip actions (Rust)

**Files:**
- Modify: `apps/desktop/src-tauri/src/library.rs` (schema migration, Clip fields, queries)
- Modify: `apps/desktop/src-tauri/src/commands.rs` (new commands; `add_clip_in_background` / export register rows with kind and app), `lib.rs` (invoke_handler)
- Create: `apps/desktop/src-tauri/src/clip_files.rs` (pure filename logic plus OS actions), `clip_files_tests.rs`
- Modify: `apps/desktop/src-tauri/Cargo.toml` (add `trash` at an exact version; windows features for clipboard and disk space if needed)
- Modify: `apps/desktop/src/types.ts`, `apps/desktop/src/api.ts` (bindings only)

**Interfaces (Produces):**
- `Clip` gains `kind: String` (`"replay"|"recording"|"export"`), `app: Option<String>`, `title: Option<String>`, `favorite: bool`, `missing: bool`. `missing` is computed at query time, not stored. TS mirror: `kind: "replay"|"recording"|"export"; app: string|null; title: string|null; favorite: boolean; missing: boolean`.
- `library::migrate(conn: &Connection) -> Result<()>`. It adds missing columns (`kind TEXT`, `app TEXT`, `title TEXT`, `favorite INTEGER DEFAULT 0`), guarded by `PRAGMA table_info`, and backfills `kind` with `infer_kind(filename)`. `init_db` calls it.
- `pub fn infer_kind(filename: &str) -> &'static str`: `replay_` prefix (case-insensitive) gives `"replay"`, anything else `"recording"`.
- `library::add_clip_to_db(filepath, meta, kind: &str, app: Option<&str>, title: Option<&str>) -> Result<Clip>`. Update every caller.
- `clip_files::sanitize_title(t: &str) -> String`:
  - strips `<>:"/\|?*` and control characters, plus trailing dots and spaces
  - caps at 120 characters
  - reserved names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`, case-insensitive, with or without extension) get a trailing `_`
  - an empty result is `"clip"`
- `clip_files::unique_path(dir: &Path, stem: &str, ext: &str, exists: impl Fn(&Path)->bool) -> PathBuf`: `stem.ext`, then `stem (2).ext`, `stem (3).ext`, and so on.
- Tauri commands:
  - `rename_clip(clip_id: i64, title: String) -> Result<Clip, String>`: keeps the extension, uses `sanitize_title` and `unique_path`, and updates `filename`, `filepath` and `title`. A rename to the same name is a no-op that only sets `title`.
  - `set_favorite(clip_id: i64, favorite: bool) -> Result<(), String>`
  - `remove_clip(clip_id: i64, mode: String) -> Result<(), String>`: `"library"` deletes the row only; `"recycle"` sends the file to the Recycle Bin via `trash` and then deletes the row. A file already missing during recycle just removes the row. This replaces `delete_clip`; delete the old command and API.
  - `reveal_in_explorer(path: String) -> Result<(), String>`: spawns `explorer.exe /select,"<path>"`.
  - `copy_files_to_clipboard(paths: Vec<String>) -> Result<(), String>`: CF_HDROP via the Win32 clipboard (`OpenClipboard`/`EmptyClipboard`/`SetClipboardData` with a `DROPFILES` global block, wide paths).
  - `storage_summary() -> Vec<FolderUsage { folder: String, clips_bytes: u64, clip_count: u32, free_bytes: Option<u64> }>`: grouped by each clip's parent directory; free space via `GetDiskFreeSpaceExW`.
  - The `get_clips` query returns all rows with `missing` set by `Path::exists`, newest first. The search parameter stays accepted, but the UI now filters client-side.
- Error mapping: an OS "in use" error (`ERROR_SHARING_VIOLATION` 32, or a `PermissionDenied` while the file exists) becomes the exact message `The file is open in another program. Close it and try again.` (`clip_files::friendly_io_error(e: &io::Error) -> String`).
- `export_clip` registers the output as a new row: kind `export`, the source's app, and title `"<source title or stem> (trim)"`. The output path is `<source stem> (trim).<ext>` via `unique_path` in the source folder. The export command gains `source_clip_id: i64` and computes the path itself. Update the TS `exportClip(sourceClipId, start, end, format) -> Promise<Clip>`.

- [ ] **Step 1: Write failing tests** in `clip_files_tests.rs` and `library.rs` tests:
  - `sanitize_title`: `"a<b>:c?"` gives `"abc"`, `"CON"` gives `"CON_"`, `"name. "` gives `"name"`, `""` gives `"clip"`, and a 200-character string is capped at 120.
  - `unique_path_suffixes`: with `x.mp4` and `x (2).mp4` existing, the result is `x (3).mp4`.
  - `infer_kind`: `replay_2026.mp4` gives replay, `recording_x.mp4` and `foo.mp4` give recording.
  - `rename_reports_in_use`: `friendly_io_error` of a raw OS error 32 equals the exact message.
  - `migrates_old_schema_idempotently`: create the old schema (copy the current CREATE TABLE) in a temp DB, insert `replay_a.mp4` and `rec_b.mp4`, run `migrate` twice, and check the kinds, `favorite=0` and NULL `app`/`title`.
  - `get_clips_marks_missing`: one row pointing to an existing temp file and one to a deleted file.
  - `storage_groups_by_parent`.
  - The library functions should take a `&Connection` or a DB path so tests use a temp DB. Refactor `db_path()` usage accordingly.
- [ ] **Step 2:** `cargo test -p cliplite`. Expected: FAIL (missing functions).
- [ ] **Step 3:** Implement. Add the TS types and API bindings.
- [ ] **Step 4:** Run the full verification set from Global Constraints. Expected: green.
- [ ] **Step 5:** Commit `feat(library): schema v2 (kind/app/title/favorite), rename, recycle, reveal, copy, storage`.

### Task 2: Source app for each clip

**Files:**
- Modify: `apps/desktop/src-tauri/src/elevation.rs` (the foreground watcher keeps the last non-self app)
- Create: `apps/desktop/src-tauri/src/source_app.rs` (+ tests): display name lookup and pure choice logic
- Modify: `commands.rs` (capture the app in `save_replay_core` and `start_recording_core`, then pass it to the clip row), `settings.rs` (`{app}` template token)

**Interfaces:**
- Consumes: T1 `add_clip_to_db(..., kind, app, title)`.
- Produces:
  - `source_app::AppInfo { exe: String, display: String }`
  - `source_app::display_name(exe_path: &Path) -> String`: the version-info FileDescription (`GetFileVersionInfoSizeW`/`GetFileVersionInfoW`/`VerQueryValueW` with `\StringFileInfo\<lang><cp>\FileDescription`, using the first translation). Falls back to the file stem; trims; never empty.
  - `source_app::choose(current: Option<AppInfo>, current_is_self: bool, last_non_self: Option<AppInfo>) -> Option<AppInfo>`: if the current app is not ClipLite, use it; otherwise use the last non-self app; otherwise none.
  - A shared state `LastApp(Mutex<Option<AppInfo>>)`, managed by Tauri. The watcher updates it whenever the foreground pid changes to a process other than ClipLite and the exe path can be read. Display names are cached per exe path.
  - `source_app::current(app: &AppHandle) -> Option<String>`: probes the foreground window now, applies `choose`, and returns the display name. NULL in the DB is shown as "Desktop" in the UI.
  - Settings `apply_template` supports `{app}`: the sanitized display name (use T1 `sanitize_title`), or `Desktop` when there is none. Default templates are unchanged.
  - Recordings take the app when they start; it is stored alongside the recording state and used when the row is added. Replays take it at save time.
- [ ] **Step 1: Failing tests:**
  - `choose_prefers_current_non_self`
  - `choose_falls_back_to_last_when_self`
  - `choose_none_when_nothing`
  - `template_app_token`: `"{app}_{datetime}"` with app `Valorant` gives a `Valorant_` prefix, and with none gives `Desktop_`
  - `display_name_falls_back_to_stem` for a non-existent path
- [ ] **Step 2:** `cargo test -p cliplite`. Expected: FAIL.
- [ ] **Step 3:** Implement; add windows features (`Win32_Storage_FileSystem` for version info) as needed.
- [ ] **Step 4:** Run the verification set. Expected: green.
- [ ] **Step 5:** Commit `feat: record the source app of every clip; {app} filename token`.

### Task 3: Graphite design system and app shell

**Files:**
- Rewrite: `apps/desktop/src/styles.css` (tokens on `:root` with the exact Global Constraints values, plus base, buttons, key caps, inputs, scrollbars, focus rings, and the `prefers-reduced-motion` guard)
- Create: `apps/desktop/src/components/TopBar.tsx`, `apps/desktop/src/components/Toasts.tsx` (Radix Toast provider plus a `useToast()` hook), `apps/desktop/src/capture.ts` (a `useCapture()` hook holding the status polling, buffer state and record/pause/stop/save actions moved out of `RecorderView`), `apps/desktop/src/format.ts` + `format.test.ts`, `apps/desktop/src/components/AudioSettings.tsx` (the mic and system-audio selection card moved out of `RecorderView`, keeping the `autoSelectPlan` behaviour, plus a startup effect in `App` that runs auto-select once)
- Modify: `apps/desktop/src/App.tsx` (shell: TopBar, LibraryView main, the settings button opening the existing `SettingsView` temporarily inside a Radix Dialog sheet; remove the `recorder` view; `navigate` accepts `library`/`settings`; tray events go to the library), `apps/desktop/src/main.tsx` (import the `@fontsource` CSS), `apps/desktop/src-tauri/tauri.conf.json` (1280×800 default, 960×600 minimum)
- Delete: `apps/desktop/src/components/RecorderView.tsx`, once all its behaviour lives in `capture.ts`, `TopBar` and `AudioSettings`. Keep the epoch/stale-poll protections from WS1 Task 3 (epochRef, busy re-check) intact in `useCapture`.
- `package.json`: exact versions of `@radix-ui/react-dialog`, `@radix-ui/react-context-menu`, `@radix-ui/react-dropdown-menu`, `@radix-ui/react-tooltip`, `@radix-ui/react-toast`, `@fontsource/inter`, `@fontsource/space-grotesk` and `@fontsource/jetbrains-mono`.

**Interfaces:**
- Produces:
  - `format.ts`:
    - `formatClock(secs: number) -> string`: `"m:ss"`, or `"h:mm:ss"` from 1 hour up
    - `formatBytes(n: number) -> string`: `"41 MB"`, `"1.9 GB"`, `"512 KB"`, base 1024, 0 decimals below 10 and 1 decimal above
    - `formatLocalTime(utcSqlite: string, now: Date) -> string`: `"12:24"`
    - `parseSqliteUtc(s: string) -> Date`: `"2026-12-06 17:24:18"` is UTC
  - `useCapture()` returns `{ bufferOn, bufferedSecs, bufferTargetSecs, recording, paused, elapsedSecs, busy, toggleBuffer(), saveClip(), startRecording(), pauseResume(), stopRecording() }`.
  - The `useToast()` hook provides `toast({ title, detail?, kind: "info"|"success"|"error" })`. The existing `hotkey-fired`, `replay-saved` and `elevated-foreground` handling routes through it, keeping WS1's de-duplication of the `replay_save` toast.
  - `TopBar` shows:
    - the buffer pill: live dot, meter `bufferedSecs/bufferTargetSecs` and `m:ss / m:ss`; clicking it toggles the buffer
    - **Save clip** with its key cap, using the `display` of the bound `replay_save` shortcut via `describeHotkeys`, hidden when unbound
    - **Record**, or the REC timer with Pause/Resume and Stop while recording
    - the settings icon button
- [ ] **Step 1: Failing tests** in `format.test.ts`:
  - `formatClock(130)` gives `"2:10"`, `formatClock(3725)` gives `"1:02:05"`, `formatClock(0)` gives `"0:00"`
  - `formatBytes(43_000_000)` gives `"41 MB"`, `formatBytes(2_040_109_465)` gives `"1.9 GB"`
  - `parseSqliteUtc("2026-12-06 17:24:18").toISOString()` gives `"2026-12-06T17:24:18.000Z"`
- [ ] **Step 2:** `npm test`. Expected: FAIL.
- [ ] **Step 3:** Implement the shell, styles, hooks and moved components. The existing `LibraryView` may stay as-is visually in this task; T4 rebuilds it.
- [ ] **Step 4:** Run the verification set. Also grep that no `RecorderView` import or `recorder` view remains. Expected: green.
- [ ] **Step 5:** Commit `feat(ui): Graphite design system, app shell and top capture bar`.

### Task 4: Library grid, detail panel and clip actions (frontend)

**Files:**
- Rewrite: `apps/desktop/src/components/LibraryView.tsx`
- Create:
  - `apps/desktop/src/components/library/Sidebar.tsx`
  - `ClipGrid.tsx`
  - `ClipCard.tsx`
  - `DetailPanel.tsx`
  - `ClipMenu.tsx` (the Radix ContextMenu items, shared with the panel buttons)
  - `ConfirmDelete.tsx` (Radix Dialog)
  - `apps/desktop/src/library.ts` + `library.test.ts`
- Delete: `apps/desktop/src/components/TrimDialog.tsx` (trim moves into `DetailPanel`)

**Interfaces:**
- Consumes:
  - T1: `Clip` fields, `renameClip`, `setFavorite`, `removeClip(id, "library"|"recycle")`, `revealInExplorer`, `copyFilesToClipboard`, `storageSummary`, `exportClip(sourceClipId, start, end, format) -> Clip`, `getClips`
  - T3: `format.ts`, `useToast`, `useCapture` (refresh on save)
- Produces (`library.ts`, pure):
  - `displayTitle(c: Clip, now: Date) -> string`: `c.title ?? "${c.app ?? "Desktop"} · ${formatLocalTime(c.created_at, now)}"`
  - `groupByDay(clips: Clip[], now: Date) -> { label: string; clips: Clip[] }[]`: local days, labels `"Today"`, `"Yesterday"`, then `"Mon 1 Dec"` style (`toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" })`), newest group first
  - `filterClips(clips, f: { view: "all"|"replay"|"recording"|"favorites"; app?: string; folder?: string; query: string }) -> Clip[]`: `"recording"` includes `export` kinds; the query matches title, filename, tags and app, case-insensitive
  - `sortClips(clips, by: "newest"|"longest"|"largest") -> Clip[]`
  - `counts(clips) -> { all, replay, recording, favorites, apps: Record<string, number> }`
- Behaviour (spec goals 3–6, 10 and §7a):
  - Thumbnails use `loading="lazy"`.
  - The hover preview starts after 300 ms (muted, looped, `src` set only while hovering) and stops on leave. At most one video plays app-wide. A video error falls back to the thumbnail.
  - Clicking selects the clip and opens the panel; double-clicking opens it in the default player (`openPath`).
  - Keyboard on the focused or selected card: Enter opens, Ctrl+E reveals, Ctrl+C copies the file, F2 renames, Del opens the delete confirm.
  - The detail panel holds a `<video controls>`, trim handles on a scrub bar (start and end, minimum 1 s apart) and an Export button with a format menu (MP4/WebM/GIF). It also shows the facts and editable tags (`updateClipTags`) and the buttons Reveal, Export…, Copy and Rename.
  - Rename is inline: the title becomes an input; Enter saves, Esc cancels. The toast shows the final name.
  - Before rename or delete of the selected clip, set the panel's and any hover video's `src` to `""` and call `load()`.
  - Missing cards show "File missing" with only "Remove from library" enabled.
  - Empty library: "Your clips will show up here. Press <keycap> to save the last <m:ss>.", using the bound shortcut and buffer length.
  - The list refreshes on mount, window focus, `replay-saved`, `recording-finished` (check the existing event names in Rust) and after each action.
  - Below 1100 px the panel becomes an overlay; below 760 px the sidebar collapses to icons.
- [ ] **Step 1: Failing tests** in `library.test.ts`:
  - `groupByDay`: `now = 2026-12-06T10:00 local`; a clip at `2026-12-06 04:30:00` UTC lands in the local day it maps to. Compute the expectation with the same local conversion, and include one case that is a different calendar day in UTC than in local time (construct `now` and timestamps via a local `Date` so the test is TZ-independent).
  - `displayTitle` fallback with `app` null gives `"Desktop · HH:MM"`, and a title wins.
  - `filterClips`: the favorites view, the app filter, the recording view including exports, and a query matching the app name case-insensitively.
  - `sortClips` for each mode.
  - `counts`.
- [ ] **Step 2:** `npm test`. Expected: FAIL.
- [ ] **Step 3:** Implement the components with Graphite styles matching the mockup (card, badge, duration pill, panel, menu).
- [ ] **Step 4:** Run the verification set. Expected: green.
- [ ] **Step 5:** Commit `feat(ui): library grid, previews, detail panel with trim, clip actions`.

### Task 5: Settings side panel

**Files:**
- Create: `apps/desktop/src/components/settings/SettingsSheet.tsx` (Radix Dialog, side sheet from the right, 520 px wide, full width below 760 px), with section components `CaptureSection.tsx`, `AudioSection.tsx` (wraps T3 `AudioSettings`), `ReplaySection.tsx`, `HotkeysSection.tsx` (wraps the existing `HotkeyRecorder`), `StorageSection.tsx` and `DiagnosticsSection.tsx` (wraps the existing `DebugPanel`, collapsed by default)
- Modify: `App.tsx` (open the sheet from the TopBar settings button, from `navigate:"settings"` and from the tray), `apps/desktop/src/hotkeys.ts` or a new `settingsDiff.ts` (`captureChanged`)
- Delete: `apps/desktop/src/components/SettingsView.tsx`, once every field it had lives in a section. Check against the `Settings` type in `types.ts` that every field is editable somewhere, as before.

**Interfaces:**
- Consumes: T3 `useToast`, `AudioSettings`; the existing `saveSettings`, `applyHotkeys`, `applyCaptureSettings`, `hotkeysChanged`.
- Produces: `captureChanged(old: Settings, next: Settings) -> boolean`, true when any capture-affecting field differs: monitor, fps, quality, encoder, cursor, audio device names and ids, `replay_buffer_duration_secs`, `max_replay_buffer_size_mb`. Folder and template changes don't count. Save calls `saveSettings`, then `applyHotkeys` only if `hotkeysChanged`, then `applyCaptureSettings` only if `captureChanged`, then a "Settings saved" toast. The sheet keeps unsaved edits while open and shows a Save / Discard footer.
- The Replay section includes "After saving a clip" (`replay_clear_after_save`: "Start fresh (clear the buffer)" / "Keep rolling (next clip may overlap)").
- The Storage section has folder pickers (existing dialog plugin) and the two filename templates, with a hint listing the tokens `{datetime}`, `{app}` and any other tokens `apply_template` supports.
- [ ] **Step 1: Failing tests:**
  - `captureChanged`: fps changed gives true, output folder changed gives false, mic id changed gives true, `replay_clear_after_save` changed gives false
  - `settings_fields_all_editable`: a vitest that imports the list of field keys each section declares (`export const FIELDS = [...]` per section) and asserts that their union covers every key of a sample `Settings` object, except `settings_version` and `hotkeys` (covered by `HotkeysSection`)
- [ ] **Step 2:** `npm test`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run the verification set. Expected: green.
- [ ] **Step 5:** Commit `feat(ui): settings side panel with sectioned settings`.
