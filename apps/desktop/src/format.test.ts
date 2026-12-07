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
  it("rounds before choosing the unit and the decimals", () => {
    expect(formatBytes(1023.6 * 1024)).toBe("1.0 MB");
    expect(formatBytes(9.96 * 1024 * 1024)).toBe("10 MB");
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
  // vitest.config.ts runs the tests in Asia/Kolkata (UTC+05:30, no DST).
  const now = new Date("2026-12-07T12:00:00Z");
  it("runs in the fixed test zone", () => {
    expect(new Date("2026-12-06T00:00:00Z").getTimezoneOffset()).toBe(-330);
  });
  it("converts the stored UTC time to local HH:MM", () => {
    expect(formatLocalTime("2026-12-06 17:24:18", now)).toBe("22:54");
  });
  it("crosses midnight into the next local day", () => {
    expect(formatLocalTime("2026-12-06 20:00:00", now)).toBe("01:30");
  });
});
