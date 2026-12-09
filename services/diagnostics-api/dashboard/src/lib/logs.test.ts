import { describe, expect, it } from "vitest";
import { filterLogs, highlight, levelCounts, type LogLine } from "./logs";

const lines: LogLine[] = [
  { n: 1, ts: "2026-12-09T10:00:00Z", level: "INFO", msg: "engine started" },
  { n: 2, ts: "2026-12-09T10:00:01Z", level: "WARN", msg: "fps low: 70/144" },
  { n: 3, ts: null, level: "ERROR", msg: "Encoder init FAILED", extra: '{"code":-22}' },
  { n: 4, ts: null, level: null, msg: "ffmpeg banner" },
  { n: 5, ts: null, level: "DEBUG", msg: "tick" },
];

describe("filterLogs", () => {
  it("returns everything with no filter", () => {
    expect(filterLogs(lines, { query: "", minLevel: "ALL" })).toHaveLength(5);
  });
  it("filters by minimum level and drops unlevelled lines", () => {
    expect(filterLogs(lines, { query: "", minLevel: "WARN" }).map((l) => l.n)).toEqual([2, 3]);
    expect(filterLogs(lines, { query: "", minLevel: "ERROR" }).map((l) => l.n)).toEqual([3]);
    expect(filterLogs(lines, { query: "", minLevel: "DEBUG" }).map((l) => l.n)).toEqual([1, 2, 3, 5]);
  });
  it("searches message and extra fields case-insensitively", () => {
    expect(filterLogs(lines, { query: "failed", minLevel: "ALL" }).map((l) => l.n)).toEqual([3]);
    expect(filterLogs(lines, { query: "-22", minLevel: "ALL" }).map((l) => l.n)).toEqual([3]);
    expect(filterLogs(lines, { query: "  FPS ", minLevel: "ALL" }).map((l) => l.n)).toEqual([2]);
  });
  it("combines search and level", () => {
    expect(filterLogs(lines, { query: "e", minLevel: "ERROR" }).map((l) => l.n)).toEqual([3]);
    expect(filterLogs(lines, { query: "banner", minLevel: "INFO" })).toEqual([]);
  });
});

describe("levelCounts", () => {
  it("counts lines per level", () => {
    expect(levelCounts(lines)).toEqual({ TRACE: 0, DEBUG: 1, INFO: 1, WARN: 1, ERROR: 1, OTHER: 1 });
  });
});

describe("highlight", () => {
  it("splits text around case-insensitive matches", () => {
    expect(highlight("Encoder init FAILED, failed again", "failed")).toEqual([
      { text: "Encoder init ", match: false },
      { text: "FAILED", match: true },
      { text: ", ", match: false },
      { text: "failed", match: true },
      { text: " again", match: false },
    ]);
  });
  it("returns the whole text when there is no query or match", () => {
    expect(highlight("abc", "")).toEqual([{ text: "abc", match: false }]);
    expect(highlight("abc", "z")).toEqual([{ text: "abc", match: false }]);
  });
  it("treats regex characters literally", () => {
    expect(highlight("a.b(c)", "(c)")).toEqual([
      { text: "a.b", match: false },
      { text: "(c)", match: true },
    ]);
  });
});
