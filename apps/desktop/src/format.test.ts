import { describe, it, expect } from "vitest";
import { formatBytes, formatClock, formatLocalTime, parseSqliteUtc } from "./format";

describe("formatClock", () => {
  it("m:ss below an hour", () => {
    expect(formatClock(130)).toBe("2:10");
    expect(formatClock(0)).toBe("0:00");
    expect(formatClock(59.9)).toBe("0:59");
  });
  it("h:mm:ss from one hour up", () => {
    expect(formatClock(3725)).toBe("1:02:05");
    expect(formatClock(3600)).toBe("1:00:00");
  });
  it("never shows a negative or NaN clock", () => {
    expect(formatClock(-5)).toBe("0:00");
    expect(formatClock(NaN)).toBe("0:00");
  });
});

describe("formatBytes", () => {
  it("base 1024, whole numbers from 10 up, one decimal below", () => {
    expect(formatBytes(43_000_000)).toBe("41 MB");
    expect(formatBytes(2_040_109_465)).toBe("1.9 GB");
    expect(formatBytes(512 * 1024)).toBe("512 KB");
  });
  it("small values", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(900)).toBe("900 B");
  });
});

describe("parseSqliteUtc", () => {
  it("reads SQLite datetime('now') text as UTC", () => {
    expect(parseSqliteUtc("2026-12-06 17:24:18").toISOString()).toBe("2026-12-06T17:24:18.000Z");
  });
});

describe("formatLocalTime", () => {
  it("shows the local wall-clock time as HH:MM", () => {
    const d = parseSqliteUtc("2026-12-06 17:24:18");
    const hh = String(d.getHours()).padStart(2, "0");
    const mm = String(d.getMinutes()).padStart(2, "0");
    expect(formatLocalTime("2026-12-06 17:24:18", new Date(2026, 11, 6, 20))).toBe(`${hh}:${mm}`);
  });
});
