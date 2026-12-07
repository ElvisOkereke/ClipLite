# ClipLite — Library-first UI redesign (Graphite)

Status: approved by owner 2026-12-06; implemented on phase2/ui-redesign
Base branch: `phase1/hardening` (contains WS2 engine, WS1 hotkeys, replay/thumbnail fixes)
Mockup: `.superpowers/mockups/cliplite-library.html`, "Graphite" scheme (local, gitignored). The owner chose Graphite and accepted the layout without changes.

## 1. Intent

The owner tested the app and found it hard to use: "we need to redo the entire UI to make it more user friendly". The library is unfinished: thumbnails and previews don't work, and quality-of-life actions such as "reveal in Explorer" are missing. They also want a better color scheme.

Hotkeys now drive capture, and the owner's real pain is finding clips among generically named files. So the window becomes a place to **find, watch and manage clips**. Capture status stays visible in a slim top bar, and settings move into a side panel.

The project is also a public portfolio piece, so the UI should look deliberate and polished in screenshots.

## 2. Goals

1. **Opens on the library.** The window opens on a clip grid with real thumbnails, grouped by day (Today, Yesterday, then dates), newest first.
2. **Top status bar on every screen.** It shows:
   - replay buffer state (on/off dot, meter of buffered vs configured seconds, `m:ss / m:ss`, and a toggle on click)
   - a **Save clip** button showing its shortcut as a key cap
   - **Record**, which becomes a REC timer with **Pause/Resume** and **Stop** while recording
   - a settings button
3. **Clip cards.** Each card shows the thumbnail, a type badge (Replay or Rec), the duration, the title (see goal 8), and time · resolution · size.
   - Hovering a card plays a **muted inline preview** of the real file.
   - Clicking selects the card and opens the detail panel.
   - Double-clicking opens the file in the default player.
4. **Detail panel (right).** It contains:
   - a player with controls and **trim handles**. Export uses the existing `export_clip` (MP4/WebM/GIF).
   - facts: saved time, length, fps, size, file name
   - editable tags
   - actions: Reveal, Export…, Copy, Rename
5. **Actions** are available from a right-click menu and from the panel:
   - Reveal in Explorer (file selected)
   - Open with the default player
   - Copy file to the clipboard, so it can be pasted into Discord or Explorer
   - Rename (inline; renames the file on disk and the library row)
   - Trim or export…
   - Add or remove from favorites
   - Delete…, with an in-app confirmation offering "remove from library" or "delete file"
   - Keyboard shortcuts: Ctrl+E, Enter, Ctrl+C, F2, Del.
6. **Sidebar filters:**
   - All clips, Replays, Recordings and Favorites, each with a count
   - Sources: one entry per app the clip was captured from, with counts
   - Storage: each output folder with the space it uses
   - Search box (name, tags, app) and sort (Newest, Longest, Largest)
7. **Settings side panel**, sliding over the library. Sections:
   - Capture: monitor, fps, quality, encoder, cursor
   - Audio: mic and system devices, moved from the old recorder page
   - Replay buffer: length, cap, and "After saving a clip" (the existing clear-after-save setting)
   - Hotkeys: the existing `HotkeyRecorder`
   - Storage: folders and filename templates
   - Diagnostics: the existing DebugPanel content, collapsed
8. **Source app per clip.** When a replay is saved or a recording starts, Rust records the foreground window's app: its display name from the exe's version info (FileDescription), falling back to the exe name without `.exe`. It is stored in the library. If the foreground window is ClipLite itself, the last foreground app that wasn't ClipLite is used.
   - A clip with no app gets "Desktop".
   - The title shown on the card is `"{App} · {time}"` until the user renames the clip. A rename sets a custom title and also renames the file on disk.
   - Filename templates gain an `{app}` token. The default templates stay unchanged; the owner can opt in.
9. **Graphite visual system.** It is applied across the whole app, with tokens taken from the mockup:
   - backgrounds: bg `#121417`, panel `#181b20`, raised `#20242b`, line `#2a2f38`
   - text: fg `#e6e8ec`, muted `#8a919e`
   - accent `#4cc9f0`, with ink `#062431` for text on the accent
   - states: rec `#ef4444`, live `#22c55e`
   - type: Space Grotesk for display, Inter for body, JetBrains Mono for numbers and key caps. Fonts are bundled locally, not loaded from Google, because the app runs offline.
10. **Empty and error states.**
    - First run with no clips: "Your clips will show up here. Press Ctrl+Alt+F12 to save the last 3 minutes", using the real bound shortcut.
    - Missing file on disk: the card shows "File missing", with actions Locate… (later) and Remove from library.
    - Toasts appear in-app, bottom-right.

## 3. Non-goals (this project)

- In-game pop-ups and overlay. That is the next project, designed separately.
- AI naming, transcription and search (Phase 2).
- A light theme. The app is dark-only by design; tokens are structured so a light theme could be added later.
- A new recording or replay engine, or changes to hotkey behaviour.
- Cloud or sharing features.
- Multi-select batch actions. Nice to have; left to the builder only if trivial, otherwise it goes on the roadmap.

## 4. Anti-goals (failure even if it "works")

- **Regressions.** Nothing that works today may break: recording, pause/resume, audio selection (including auto-select persistence), replay buffer, hotkeys and the hotkey recorder, export, tray, settings persistence.
- **Generic look.** It must not look like a stock component kit or a template. It should match the mockup.
- **Freezes.** The UI must not stall on large libraries, around 1,000 clips. Thumbnails load lazily, and previews start only on hover after about 300 ms and stop on leave. At most one `<video>` plays at a time.
- **Wide asset access.** The asset protocol must not be widened beyond the thumbnails folder plus the configured output folders. Drive roots and the home folder are refused, as on `phase1/hardening`.
- **Lost data.** Rename and delete must never lose data silently. Every failure says what happened.

## 5. Constraints

- Tauri v2, React 18 + TypeScript, Rust. Windows 10/11 only.
- The two-process isolation stays. No FFmpeg or WASAPI work in the Tauri process; ffprobe and thumbnail generation already run there via subprocess.
- Verification during development: `npm run typecheck`, `npm test` (vitest), `npm run build`, `cargo build --workspace` with `-D warnings`, and `cargo test --workspace`.
  - The owner may be gaming, so no automated GUI driving and no input injection.
  - The owner runs a manual UI check at the end (§8).
- The library DB (`library.rs`, SQLite via rusqlite) migrates in place. Existing rows keep working, with `app` NULL shown as "Desktop", `favorite` 0 and `title` NULL.
- No personal information in committed fixtures, screenshots or docs.

## 6. Approaches considered

1. **Plain CSS tokens plus Radix primitives (chosen by the owner).** A hand-written Graphite stylesheet keeps the look exactly as in the mockup. Unstyled Radix primitives provide the behaviour: Context Menu, Dropdown Menu, Dialog (settings sheet and confirmations), Tooltip and Toast. They give correct keyboard handling, focus trapping and edge-aware positioning. The cost is a few small dependencies.
2. **Tailwind plus Radix.** Same result with utility classes. Rejected: it adds a build step and noisier markup for little gain at this size.
3. **A full component kit (MUI or Mantine).** Rejected: heavy, and the result looks generic, which is an anti-goal.

## 7. Decisions made in conversation

- Library-first layout (owner).
- Graphite scheme (owner).
- Approach 1 (owner).
- **Agent's calls:**
  - Hover previews play the real file, muted. No preview transcodes are generated.
  - The pop-up and overlay work is a separate next project.
  - Source app detection, the `{app}` token, and the "{App} · {time}" display title (all of goal 8).
  - Fonts bundled offline.
  - Delete confirmation in-app (the WebView `confirm()` must not be relied on).
- **Owner, earlier:** the clear-after-save setting stays, default "Start fresh".

## 7a. Detailed behaviour (agent's calls, settled after the builder check)

1. **Trim/export** writes a **new file** next to the original, named `<stem> (trim).mp4`, `.webm` or `.gif`. The original is never modified. Export adds a new library row that inherits the source clip's app, has kind `export`, and has title `"<title> (trim)"`. The old `TrimDialog` modal goes away; its logic moves into the detail panel.
2. **Source app.**
   - The foreground watcher keeps a persistent "last foreground app that isn't ClipLite". It has no time limit and starts as none.
   - A replay takes the app at the moment of saving, whatever triggered the save (hotkey, UI or tray). If ClipLite is in front, it uses the last non-ClipLite app; if there is none, the clip is "Desktop". The same rule applies to recordings at the moment they start, and the app does not change mid-recording.
   - A replay that spans several apps is labelled with the app at save time. This is acceptable: it is the app the user was in when they decided to clip.
3. **Delete** offers **Remove from library** (file kept) or **Move file to Recycle Bin** (recoverable, using the `trash` crate or `SHFileOperation` with `FOF_ALLOWUNDO`). There is no permanent delete. Before rename or delete, the UI releases any `<video>` showing that file by clearing `src`. If Windows still reports the file in use, the error says "The file is open in another program. Close it and try again."
4. **Rename.**
   - The user types a **title**. The file is renamed to the sanitized title plus the original extension, which can't be changed: Windows-illegal characters `<>:"/\|?*` and trailing dots and spaces are removed, the length is capped at 120 characters, and reserved names such as `CON` get an underscore.
   - If the name is taken, the file gets ` (2)`, ` (3)` and so on, and the UI shows the final name.
   - DB: the new `title` column stores the typed title, and `filename`/`filepath` are updated. The card shows `title`, or `"{App} · {local time}"` when there is none.
   - The asset scope covers whole folders, so a rename within a folder needs no scope change.
5. **Search, filter and sort run client-side** over the full list, which is fine at about 1,000 clips. Search covers title, filename, tags and app, and is case-insensitive.
   - Clip type comes from a new `kind` column (`replay`, `recording` or `export`). Existing rows get `replay` if the filename starts with `replay_`, otherwise `recording`.
   - New rows set `kind` explicitly from the code path that created them.
6. **Storage** in the sidebar shows, for each distinct folder that holds clips, the sum of those clips' sizes and that drive's free space. There is no folder scan. Folders are grouped by the clips' actual parent directory, so old folders still appear while they hold clips.
7. **Missing files.** Rust stats every clip's path when the list loads (cheap at this size) and returns `missing: bool`, then re-checks when the window regains focus. "Locate…" is not shown in this project.
8. **Window.** Minimum size is 960×600 and the default is 1280×800 (update `tauri.conf.json`). Below 1100 px wide, the detail panel becomes an overlay that opens on selection. Below 760 px, the sidebar collapses to icons.
9. **Playback.** Recordings and replays are H.264 MP4 (the engine's encoders), which WebView2 plays through the asset protocol, with range requests supported. If a `<video>` errors, the card keeps its thumbnail and the panel shows "Preview unavailable. Open in your player." Thumbnails already load on `phase1/hardening`, where the asset protocol was enabled.
10. **Copy** puts the file on the clipboard (CF_HDROP) only. A separate "Copy path" item is in the right-click menu.
11. **Tests.** Vitest covers the pure helpers: day grouping (stored UTC is converted to local time; "Today" and "Yesterday" are local), title fallback, search, filter, sort and filename sanitizing. Rust tests cover the DB migration on an old-schema file, `kind` inference, rename sanitizing and collisions, foreground-app fallback logic, and the storage sums.
12. **Tray and routing.** The old `recorder` page goes away. Tray "Open" shows the window on the library. Any event that targeted the recorder page now targets the library, and capture controls are always in the top bar. The `navigate` event accepts `library` and `settings`; `settings` opens the panel.

## 8. Owner's manual check (end of project)

1. Thumbnails show for existing clips.
2. Hovering plays a preview.
3. Clicking opens the panel; trim and export works.
4. Right-click → Reveal opens Explorer with the file selected.
5. Copy, then paste into Discord, attaches the file.
6. Rename changes the file name on disk.
7. Delete asks first.
8. The buffer meter moves, and Save clip shows a toast.
9. Recording shows the timer, and Pause and Stop work.
10. Settings: every section saves, the hotkey recorder works, and the audio devices are listed.
11. A new clip saved while a game is focused shows that game as its source.

## 9. Left to the builder

- Component structure and file layout under `apps/desktop/src`. Keep files focused; the current `RecorderView.tsx` (around 500 lines) should be split up, and its capture-control logic moved into the top bar and the settings panel.
- Which Radix packages to install (pin exact versions) and how state is managed (React state and context are enough; add no state library unless clearly justified).
- **Rust commands:**
  - `reveal_in_explorer` (`explorer.exe /select,`)
  - `copy_files_to_clipboard` (CF_HDROP)
  - `rename_clip`
  - `set_favorite`
  - library queries for counts, sources and storage
  - foreground-app capture at save and record time, reusing the existing foreground watcher where sensible
- Exact DB migration mechanics (`ALTER TABLE ... ADD COLUMN` guarded by `PRAGMA table_info`).
- Grid virtualisation, if 1,000 cards are measurably slow. Otherwise lazy images plus `content-visibility` are enough.
- The plan is split into tasks: design system and shell; library grid and panel; actions and Rust commands; settings panel migration; source-app detection.
