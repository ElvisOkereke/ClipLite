import { describe, it, expect } from "vitest";
import { addCard, applyNotice, expire, cardText, CARD_MS } from "./cards";
import type { OverlayNotice } from "../types";

const clip = (id: string, over: Partial<Extract<OverlayNotice, { kind: "clipSaved" }>> = {}): OverlayNotice =>
  ({ kind: "clipSaved", id, secs: 42, app: "Valorant", shortcut: "Ctrl+Alt+F12", thumbnail: null, ...over });

describe("cards reducer", () => {
  it("caps_at_three_evicts_oldest", () => {
    let cs = addCard([], clip("a"), 0);
    for (const [i, id] of ["b", "c", "d", "e"].entries()) cs = addCard(cs, clip(id), 100 * (i + 1));
    expect(cs).toHaveLength(3);
    expect(cs.map(c => (c.notice as { id: string }).id)).toEqual(["c", "d", "e"]);
    expect(new Set(cs.map(c => c.key)).size).toBe(3);
  });
  it("expires_after_3000ms", () => {
    const cs = addCard(addCard([], clip("a"), 0), clip("b"), 1000);
    expect(CARD_MS).toBe(3000);
    expect(cs[0].expiresAt).toBe(3000);
    expect(expire(cs, 2999)).toHaveLength(2);
    expect(expire(cs, 3000).map(c => (c.notice as { id: string }).id)).toEqual(["b"]);
    expect(expire(cs, 4000)).toEqual([]);
  });
  it("thumbnail_updates_existing_card", () => {
    const cs = addCard([], clip("a"), 0);
    const next = addCard(cs, { kind: "thumbnailReady", id: "a", thumbnail: "C:/t.jpg" }, 500);
    expect(next).toHaveLength(1);
    expect(next[0].key).toBe(cs[0].key);
    expect(next[0].expiresAt).toBe(cs[0].expiresAt);
    expect(next[0].notice).toMatchObject({ kind: "clipSaved", thumbnail: "C:/t.jpg" });
  });
  it("thumbnail_without_card_is_ignored", () => {
    const cs = addCard([], clip("a"), 0);
    expect(addCard(cs, { kind: "thumbnailReady", id: "zzz", thumbnail: "x" }, 1)).toEqual(cs);
  });
});

describe("pending thumbnails", () => {
  it("thumbnail arriving before its clip is applied when the clip arrives", () => {
    let st = applyNotice({ cards: [], pending: {} }, { kind: "thumbnailReady", id: "a", thumbnail: "C:/t.jpg" }, 0);
    expect(st.cards).toEqual([]);
    st = applyNotice(st, clip("a"), 10);
    expect(st.cards[0].notice).toMatchObject({ kind: "clipSaved", thumbnail: "C:/t.jpg" });
    expect(st.pending).toEqual({});
  });
  it("matching card gets the thumbnail directly", () => {
    let st = applyNotice({ cards: [], pending: {} }, clip("a"), 0);
    st = applyNotice(st, { kind: "thumbnailReady", id: "a", thumbnail: "x" }, 5);
    expect(st.cards[0].notice).toMatchObject({ thumbnail: "x" });
    expect(st.pending).toEqual({});
  });
});

describe("cardText", () => {
  it("clipSaved full", () => {
    expect(cardText(clip("a"))).toEqual({ title: "Clip saved", detail: "0:42 · Valorant · Ctrl+Alt+F12", tone: "ok" });
  });
  it("clipSaved without app/shortcut/secs", () => {
    expect(cardText(clip("a", { app: null, shortcut: null }))).toEqual({ title: "Clip saved", detail: "0:42", tone: "ok" });
    expect(cardText(clip("a", { secs: null, app: null, shortcut: "F9" })).detail).toBe("F9");
    expect(cardText(clip("a", { secs: null, app: null, shortcut: null })).detail).toBeUndefined();
  });
  it("error", () => {
    expect(cardText({ kind: "error", message: "disk full" })).toEqual({ title: "Couldn't do that", detail: "disk full", tone: "error" });
  });
  it("others", () => {
    expect(cardText({ kind: "recordingStarted", app: null }).title).toBe("Recording started");
    expect(cardText({ kind: "recordingStopped", filename: "a.mp4" })).toMatchObject({ title: "Recording saved", detail: "a.mp4" });
    expect(cardText({ kind: "recordingPaused" }).title).toBe("Recording paused");
    expect(cardText({ kind: "recordingResumed" }).title).toBe("Recording resumed");
    expect(cardText({ kind: "bufferOn", secs: 180 })).toMatchObject({ title: "Replay buffer on", detail: "Last 3:00" });
    expect(cardText({ kind: "bufferOff" }).title).toBe("Replay buffer off");
    expect(cardText({ kind: "captureRestarted" }).title).toBe("Capture restarted");
  });
});
