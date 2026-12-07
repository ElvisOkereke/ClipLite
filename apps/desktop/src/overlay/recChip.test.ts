import { describe, it, expect } from "vitest";
import { foldRec, recChipText } from "./recChip";
import type { RecState } from "../types";

const st = (over: Partial<RecState> = {}): RecState =>
  ({ recording: true, paused: false, startedAtMs: 1000, pausedTotalMs: 0, ...over });

describe("recChipText", () => {
  it("running: counts up from start minus paused time", () => {
    const r = foldRec(st({ pausedTotalMs: 2000 }), 66_000);
    expect(recChipText(r, 66_000)).toBe("REC 1:03");
    expect(recChipText(r, 67_000)).toBe("REC 1:04");
  });
  it("paused: freezes at arrival and shows PAUSED", () => {
    // paused at 11_000 after 10 s of running; pausedTotal includes the running pause
    const r = foldRec(st({ paused: true, pausedTotalMs: 500 }), 11_500);
    expect(recChipText(r, 11_500)).toBe("PAUSED");
    expect(recChipText(r, 99_000)).toBe("PAUSED");
    expect(r.frozenSecs).toBe(10);
  });
  it("resume: running again, excluding the paused span", () => {
    const resumed = foldRec(st({ pausedTotalMs: 5000 }), 21_000);
    expect(recChipText(resumed, 21_000)).toBe("REC 0:15");
  });
  it("resend while paused keeps the same frozen value", () => {
    const a = foldRec(st({ paused: true, pausedTotalMs: 500 }), 11_500);
    const b = foldRec(st({ paused: true, pausedTotalMs: 3500 }), 14_500);
    expect(b.frozenSecs).toBe(a.frozenSecs);
  });
  it("never negative", () => {
    expect(recChipText(foldRec(st(), 0), 0)).toBe("REC 0:00");
  });
});
