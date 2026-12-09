import { describe, expect, it } from "vitest";
import { formatBytes, httpsLink, relativeTime, shortId } from "./format";

describe("relativeTime", () => {
  const now = Date.parse("2026-12-09T12:00:00Z");
  it("describes recent times", () => {
    expect(relativeTime("2026-12-09T11:59:30Z", now)).toBe("just now");
    expect(relativeTime("2026-12-09T11:55:00Z", now)).toBe("5m ago");
    expect(relativeTime("2026-12-09T09:00:00Z", now)).toBe("3h ago");
    expect(relativeTime("2026-12-07T12:00:00Z", now)).toBe("2d ago");
  });
  it("falls back to a date for old times", () => {
    expect(relativeTime("2026-10-01T12:00:00Z", now)).toBe("2026-10-01");
  });
});

describe("formatBytes", () => {
  it("uses binary units", () => {
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(2048)).toBe("2.0 KB");
    expect(formatBytes(5 * 1024 * 1024)).toBe("5.0 MB");
  });
});

describe("shortId", () => {
  it("keeps the first 8 characters", () => {
    expect(shortId("0f8e2c1a-1111-2222-3333-444455556666")).toBe("0f8e2c1a");
  });
});

describe("httpsLink", () => {
  it("allows only https URLs", () => {
    expect(httpsLink("https://github.com/o/r/issues/1")).toBe("https://github.com/o/r/issues/1");
    expect(httpsLink("HTTPS://github.com/x")).toBe("HTTPS://github.com/x");
    expect(httpsLink("javascript:alert(1)")).toBeNull();
    expect(httpsLink(" https://x")).toBeNull();
    expect(httpsLink("http://github.com/x")).toBeNull();
    expect(httpsLink("data:text/html,x")).toBeNull();
    expect(httpsLink(null)).toBeNull();
    expect(httpsLink("")).toBeNull();
  });
});
