import { describe, expect, it } from "vitest";
import { sparklinePath, sparklinePoints } from "./sparkline";

describe("sparklinePoints", () => {
  it("spreads values across the width and scales to the max", () => {
    expect(sparklinePoints([0, 5, 10], 100, 20, 0)).toEqual([
      { x: 0, y: 20 },
      { x: 50, y: 10 },
      { x: 100, y: 0 },
    ]);
  });
  it("draws all zeros as a flat baseline", () => {
    const p = sparklinePoints([0, 0, 0, 0], 30, 10, 1);
    expect(p.every((pt) => pt.y === 9)).toBe(true);
  });
  it("respects padding", () => {
    const p = sparklinePoints([1, 2], 100, 20, 2);
    expect(p[0].x).toBe(2);
    expect(p[1].x).toBe(98);
    expect(p[1].y).toBe(2);
    expect(p[0].y).toBe(10);
  });
  it("centres a single value", () => {
    expect(sparklinePoints([4], 100, 20, 0)).toEqual([{ x: 50, y: 0 }]);
  });
  it("treats negative or missing values as zero", () => {
    expect(sparklinePoints([-3, Number.NaN, 2], 20, 10, 0).map((p) => p.y)).toEqual([10, 10, 0]);
  });
});

describe("sparklinePath", () => {
  it("is an SVG polyline path", () => {
    expect(sparklinePath([0, 5, 10], 100, 20, 0)).toBe("M0,20L50,10L100,0");
  });
  it("is empty for no data", () => {
    expect(sparklinePath([], 100, 20)).toBe("");
  });
  it("rounds coordinates to 2 decimals", () => {
    expect(sparklinePath([0, 1, 3], 10, 10, 0)).toBe("M0,10L5,6.67L10,0");
  });
});
