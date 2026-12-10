import { describe, expect, it } from "vitest";
import { buildFpsChart, histogramBars, linearScale, niceTicks } from "./chart";

describe("linearScale", () => {
  it("maps the domain onto the range", () => {
    const s = linearScale([0, 100], [0, 200]);
    expect(s(0)).toBe(0);
    expect(s(50)).toBe(100);
    expect(s(100)).toBe(200);
  });
  it("supports inverted ranges (SVG y grows downwards)", () => {
    const s = linearScale([0, 60], [100, 0]);
    expect(s(0)).toBe(100);
    expect(s(60)).toBe(0);
    expect(s(30)).toBe(50);
  });
  it("maps a zero-width domain to the range start instead of NaN", () => {
    const s = linearScale([5, 5], [10, 90]);
    expect(s(5)).toBe(10);
    expect(Number.isNaN(s(7))).toBe(false);
  });
});

describe("niceTicks", () => {
  it("picks round steps covering the range", () => {
    expect(niceTicks(0, 144, 4)).toEqual([0, 50, 100, 150]);
    expect(niceTicks(0, 60, 4)).toEqual([0, 20, 40, 60]);
    expect(niceTicks(0, 1, 5)).toEqual([0, 0.2, 0.4, 0.6, 0.8, 1]);
  });
  it("handles an empty span", () => {
    expect(niceTicks(0, 0, 4)).toEqual([0]);
  });
});

const sample = (t: number, actual: number, stalls = 0, target = 60) => ({
  t,
  target_fps: target,
  actual_fps: actual,
  stalls,
  ring_secs: 30,
});

describe("buildFpsChart", () => {
  const dims = { width: 400, height: 200, pad: { top: 10, right: 10, bottom: 20, left: 30 } };

  it("returns nothing to draw for no samples", () => {
    const c = buildFpsChart([], dims);
    expect(c.line).toBe("");
    expect(c.stalls).toEqual([]);
  });

  it("plots seconds since the first sample against fps with a target line", () => {
    const c = buildFpsChart([sample(1000, 60), sample(1001, 30), sample(1002, 60)], dims);
    expect(c.points[0].x).toBe(30);
    expect(c.points[2].x).toBe(390);
    expect(c.points[0].secs).toBe(0);
    expect(c.points[2].secs).toBe(2);
    expect(c.line.startsWith("M30,")).toBe(true);
    expect(c.line.split("L").length).toBe(3);
    expect(c.yMax).toBeGreaterThanOrEqual(60);
    expect(c.targetY).toBeCloseTo(c.y(60));
    expect(c.points[1].y).toBeCloseTo(c.y(30));
  });

  it("marks samples with stalls", () => {
    const c = buildFpsChart([sample(0, 60), sample(1, 55, 3), sample(2, 60), sample(3, 20, 1)], dims);
    expect(c.stalls.map((s) => s.secs)).toEqual([1, 3]);
    expect(c.stalls[0].count).toBe(3);
  });

  it("breaks the line at gaps longer than 2 s instead of bridging them", () => {
    const c = buildFpsChart([sample(0, 60), sample(1, 60), sample(10, 60), sample(11, 60)], dims);
    expect((c.line.match(/M/g) ?? []).length).toBe(2);
  });

  it("uses the highest target when the target changes", () => {
    const c = buildFpsChart([sample(0, 50, 0, 60), sample(1, 100, 0, 144)], dims);
    expect(c.target).toBe(144);
    expect(c.yMax).toBeGreaterThanOrEqual(144);
  });

  it("sorts samples by time", () => {
    const c = buildFpsChart([sample(5, 10), sample(3, 20), sample(4, 30)], dims);
    expect(c.points.map((p) => p.fps)).toEqual([20, 30, 10]);
  });
});

describe("histogramBars", () => {
  const dims = { width: 300, height: 100, pad: { top: 0, right: 0, bottom: 0, left: 0 } };

  it("gives each bucket a bar scaled to the largest count", () => {
    const bars = histogramBars(
      [
        [1, 100],
        [2, 50],
        [30, 1],
      ],
      dims,
    );
    expect(bars.map((b) => b.label)).toEqual(["1", "2", "30+"]);
    expect(bars[0].h).toBe(100);
    expect(bars[1].h).toBe(50);
    expect(bars[0].y).toBe(0);
    expect(bars[1].y).toBe(50);
    // Equal-width bars with a 2px gap between neighbours.
    expect(bars[1].x - (bars[0].x + bars[0].w)).toBeCloseTo(2);
  });

  it("keeps a visible sliver for tiny non-zero counts", () => {
    const bars = histogramBars(
      [
        [1, 100000],
        [5, 1],
      ],
      dims,
    );
    expect(bars[1].h).toBeGreaterThanOrEqual(1);
  });

  it("is empty for no buckets", () => {
    expect(histogramBars([], dims)).toEqual([]);
  });
});
