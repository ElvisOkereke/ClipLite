import { describe, it, expect } from "vitest";
import { NOTHING_NEW, replaySaveFailure, replayTargetSecs, shouldAnnounceRestart } from "./replay";

describe("replaySaveFailure", () => {
  it("nothing new since a clearing save: plain message, buffer still running", () => {
    expect(replaySaveFailure(NOTHING_NEW)).toEqual({ status: "Nothing new since the last clip", bufferOk: true });
    expect(replaySaveFailure(new Error(NOTHING_NEW))).toEqual({ status: NOTHING_NEW, bufferOk: true });
  });
  it("other failures: error prefix, buffer state unknown", () => {
    expect(replaySaveFailure("save failed: disk full")).toEqual({ status: "Replay save error: save failed: disk full", bufferOk: false });
  });
});

describe("shouldAnnounceRestart", () => {
  it("follows the backend's notify flag; older payloads without it announce", () => {
    expect(shouldAnnounceRestart({ reason: "x", restarts: 1, notify: true })).toBe(true);
    expect(shouldAnnounceRestart({ reason: "x", restarts: 2, notify: false })).toBe(false);
    expect(shouldAnnounceRestart({ reason: "x", restarts: 1 })).toBe(true);
    expect(shouldAnnounceRestart(null)).toBe(true);
  });
});

describe("hotkey save toast", () => {
  it("nothing new is information, not an error", async () => {
    const { firedMessage } = await import("./hotkeys");
    expect(firedMessage({ action: "replay_save", error: NOTHING_NEW } as any)).toEqual({ text: NOTHING_NEW, error: false });
    expect(firedMessage({ action: "replay_save", error: "disk full" } as any)).toEqual({ text: "disk full", error: true });
  });
});

describe("replayTargetSecs", () => {
  it("offered lengths pass through, anything else is off", () => {
    expect(replayTargetSecs(180)).toBe(180);
    expect(replayTargetSecs(0)).toBe(0);
    expect(replayTargetSecs(45)).toBe(0);
  });
});
