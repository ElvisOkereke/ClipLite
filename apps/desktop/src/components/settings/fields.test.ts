import { describe, it, expect } from "vitest";
import { SAMPLE } from "../../settingsFixture";
import { FIELDS as capture } from "./CaptureSection";
import { FIELDS as audio } from "./AudioSection";
import { FIELDS as replay } from "./ReplaySection";
import { FIELDS as storage } from "./StorageSection";
import { FIELDS as diagnostics } from "./DiagnosticsSection";
import { FIELDS as overlay } from "./OverlaySection";
import { FIELDS as hotkeys } from "./HotkeysSection";
import { PRESERVED_FIELDS as preserved } from "./fields";

describe("settings_fields_all_editable", () => {
  it("every Settings key is declared by a section", () => {
    const declared = new Set<string>([...capture, ...audio, ...replay, ...storage, ...diagnostics, ...hotkeys, ...preserved, ...overlay]);
    // hotkeys: HotkeysSection; settings_version lives only in Rust.
    const missing = Object.keys(SAMPLE).filter(k => !declared.has(k));
    expect(missing).toEqual([]);
  });
  it("sections declare no unknown keys", () => {
    const known = new Set(Object.keys(SAMPLE));
    const all = [...capture, ...audio, ...replay, ...storage, ...diagnostics, ...hotkeys, ...preserved, ...overlay];
    expect(all.filter(k => !known.has(k))).toEqual([]);
  });
});
