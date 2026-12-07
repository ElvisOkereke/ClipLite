import { describe, it, expect } from "vitest";
import {
  counts, dayLabel, displayTitle, filterClips, groupByDay, isSameLocalDay, mergeClips, parentDir, sortClips,
} from "./library";
import type { Clip } from "./types";

/** SQLite `datetime('now')` text (UTC, no zone) for a given instant. */
const sqliteUtc = (d: Date) => d.toISOString().slice(0, 19).replace("T", " ");

let nextId = 1;
function clip(p: Partial<Clip> = {}): Clip {
  const id = nextId++;
  return {
    id,
    filename: `replay_${id}.mp4`,
    filepath: `C:\\Clips\\replay_${id}.mp4`,
    duration_s: 30,
    width: 1920,
    height: 1080,
    fps: 60,
    filesize_b: 1000,
    format: "mp4",
    created_at: "2026-12-06 04:30:00",
    tags: "",
    thumbnail: "",
    kind: "replay",
    app: null,
    title: null,
    favorite: false,
    missing: false,
    ...p,
  };
}

const sameLocalDay = (a: Date, b: Date) =>
  a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
const shortDate = (d: Date) => d.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" });

describe("groupByDay", () => {
  // Built from local Date parts, so the test holds in any zone.
  const now = new Date(2026, 11, 6, 10, 0);

  it("puts a stored UTC time in the local day it maps to", () => {
    const at = new Date("2026-12-06T04:30:00Z");
    const yesterday = new Date(2026, 11, 5, 12, 0);
    const expected = sameLocalDay(at, now) ? "Today" : sameLocalDay(at, yesterday) ? "Yesterday" : shortDate(at);
    const groups = groupByDay([clip({ created_at: "2026-12-06 04:30:00" })], now);
    expect(groups.map(g => g.label)).toEqual([expected]);
  });

  it("uses the local calendar day, not the UTC one, near midnight", () => {
    // 00:30 and 23:30 local: in any zone away from UTC one of these falls on a
    // different UTC calendar day than its local one.
    const justAfter = new Date(2026, 11, 6, 0, 30);
    const justBefore = new Date(2026, 11, 5, 23, 30);
    const a = clip({ created_at: sqliteUtc(justAfter) });
    const b = clip({ created_at: sqliteUtc(justBefore) });
    const groups = groupByDay([a, b], now);
    expect(groups).toEqual([
      { label: "Today", clips: [a] },
      { label: "Yesterday", clips: [b] },
    ]);
  });

  // Runs under vitest.config.ts (Asia/Kolkata); skipped if the zone is overridden.
  it.runIf(now.getTimezoneOffset() === -330)("fixed zone check: a UTC-previous-day clip is still Today locally (Asia/Kolkata)", () => {
    // vitest.config.ts pins TZ to UTC+05:30: 2026-12-05 19:00 UTC is 00:30 on the 6th locally.
    const c = clip({ created_at: "2026-12-05 19:00:00" });
    expect(groupByDay([c], now)[0].label).toBe("Today");
  });

  it("labels older days by date, newest group first, keeping order within a group", () => {
    const d3a = new Date(2026, 11, 3, 18, 0);
    const d3b = new Date(2026, 11, 3, 9, 0);
    const d1 = new Date(2026, 11, 1, 9, 0);
    const today = new Date(2026, 11, 6, 9, 0);
    const c1 = clip({ created_at: sqliteUtc(d1) });
    const c3a = clip({ created_at: sqliteUtc(d3a) });
    const c3b = clip({ created_at: sqliteUtc(d3b) });
    const ct = clip({ created_at: sqliteUtc(today) });
    const groups = groupByDay([c1, c3a, ct, c3b], now);
    expect(groups.map(g => g.label)).toEqual(["Today", shortDate(d3a), shortDate(d1)]);
    expect(groups[1].clips).toEqual([c3a, c3b]);
  });
});

describe("displayTitle", () => {
  const now = new Date(2026, 11, 6, 10, 0);
  it("falls back to Desktop and the local HH:MM", () => {
    const at = new Date(2026, 11, 6, 9, 5);
    const c = clip({ app: null, title: null, created_at: sqliteUtc(at) });
    expect(displayTitle(c, now)).toBe("Desktop · 09:05");
  });
  it("uses the app when known", () => {
    const at = new Date(2026, 11, 6, 21, 40);
    expect(displayTitle(clip({ app: "Valorant", created_at: sqliteUtc(at) }), now)).toBe("Valorant · 21:40");
  });
  it("a custom title wins", () => {
    expect(displayTitle(clip({ app: "Valorant", title: "ace on Ascent" }), now)).toBe("ace on Ascent");
  });
});

describe("filterClips", () => {
  const fav = clip({ favorite: true, app: "Valorant" });
  const rec = clip({ kind: "recording", app: "Discord", filename: "recording_1.mp4" });
  const exp = clip({ kind: "export", app: "Valorant", title: "ace (trim)" });
  const desk = clip({ kind: "replay", app: null, tags: "funny, clutch", filepath: "D:\\Other\\x.mp4" });
  const all = [fav, rec, exp, desk];
  const base = { view: "all" as const, query: "" };

  it("all returns everything", () => {
    expect(filterClips(all, base)).toEqual(all);
  });
  it("favorites view", () => {
    expect(filterClips(all, { ...base, view: "favorites" })).toEqual([fav]);
  });
  it("replay view", () => {
    expect(filterClips(all, { ...base, view: "replay" })).toEqual([fav, desk]);
  });
  it("recording view includes exports", () => {
    expect(filterClips(all, { ...base, view: "recording" })).toEqual([rec, exp]);
  });
  it("app filter, with no app meaning Desktop", () => {
    expect(filterClips(all, { ...base, app: "Valorant" })).toEqual([fav, exp]);
    expect(filterClips(all, { ...base, app: "Desktop" })).toEqual([desk]);
  });
  it("folder filter by the clip's parent directory", () => {
    expect(filterClips(all, { ...base, folder: "D:\\Other" })).toEqual([desk]);
  });
  it("query matches the app name case-insensitively", () => {
    expect(filterClips(all, { ...base, query: "disCORD" })).toEqual([rec]);
  });
  it("query matches title, filename and tags", () => {
    expect(filterClips(all, { ...base, query: "TRIM" })).toEqual([exp]);
    expect(filterClips(all, { ...base, query: "recording_1" })).toEqual([rec]);
    expect(filterClips(all, { ...base, query: "clutch" })).toEqual([desk]);
  });
  it("filters combine", () => {
    expect(filterClips(all, { view: "recording", app: "Valorant", query: "" })).toEqual([exp]);
  });
});

describe("sortClips", () => {
  const a = clip({ created_at: "2026-12-06 08:00:00", duration_s: 10, filesize_b: 500 });
  const b = clip({ created_at: "2026-12-06 09:00:00", duration_s: 90, filesize_b: 100 });
  const c = clip({ created_at: "2026-12-05 23:00:00", duration_s: 40, filesize_b: 900 });
  it("newest", () => expect(sortClips([a, b, c], "newest")).toEqual([b, a, c]));
  it("longest", () => expect(sortClips([a, b, c], "longest")).toEqual([b, c, a]));
  it("largest", () => expect(sortClips([a, b, c], "largest")).toEqual([c, a, b]));
  it("does not mutate the input", () => {
    const input = [a, b, c];
    sortClips(input, "longest");
    expect(input).toEqual([a, b, c]);
  });
});

describe("counts", () => {
  it("counts views and apps", () => {
    const cs = [
      clip({ kind: "replay", app: "Valorant", favorite: true }),
      clip({ kind: "replay", app: null }),
      clip({ kind: "recording", app: "Valorant" }),
      clip({ kind: "export", app: "Valorant", favorite: true }),
    ];
    expect(counts(cs)).toEqual({
      all: 4, replay: 2, recording: 2, favorites: 2,
      apps: { Valorant: 3, Desktop: 1 },
    });
  });
});

describe("parentDir", () => {
  it("drops the last path component, either slash", () => {
    expect(parentDir("C:\\Clips\\a.mp4")).toBe("C:\\Clips");
    expect(parentDir("C:/Clips/sub/a.mp4")).toBe("C:/Clips/sub");
  });
});

describe("mergeClips", () => {
  it("keeps the old object for an unchanged row, so memoized cards skip rendering", () => {
    const a = clip({ title: "a" });
    const b = clip({ title: "b" });
    const next = mergeClips([a, b], [{ ...a }, { ...b, favorite: true }]);
    expect(next[0]).toBe(a);
    expect(next[1]).not.toBe(b);
    expect(next[1].favorite).toBe(true);
  });
  it("follows the new list's order and membership", () => {
    const a = clip();
    const b = clip();
    const c = clip();
    const next = mergeClips([a, b], [{ ...c }, { ...a }]);
    expect(next.map(x => x.id)).toEqual([c.id, a.id]);
    expect(next[1]).toBe(a);
  });
  it("returns the previous array when nothing changed", () => {
    const a = clip();
    const prev = [a];
    expect(mergeClips(prev, [{ ...a }])).toBe(prev);
  });
});

describe("dayLabel", () => {
  const now = new Date(2026, 11, 6, 10, 0);
  it("Today, Yesterday, then the short date", () => {
    const older = new Date(2026, 11, 1, 9, 0);
    expect(dayLabel(sqliteUtc(new Date(2026, 11, 6, 0, 5)), now)).toBe("Today");
    expect(dayLabel(sqliteUtc(new Date(2026, 11, 5, 23, 55)), now)).toBe("Yesterday");
    expect(dayLabel(sqliteUtc(older), now)).toBe(
      older.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" }));
  });
});

describe("sameLocalDay", () => {
  it("compares local calendar days", () => {
    expect(isSameLocalDay(new Date(2026, 11, 6, 0, 1), new Date(2026, 11, 6, 23, 59))).toBe(true);
    expect(isSameLocalDay(new Date(2026, 11, 6, 0, 1), new Date(2026, 11, 5, 23, 59))).toBe(false);
  });
});
