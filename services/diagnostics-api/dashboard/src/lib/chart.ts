// Pure geometry for the plain-SVG charts (no chart library).

export type Scale = (v: number) => number;

export interface Pad {
  top: number;
  right: number;
  bottom: number;
  left: number;
}

export interface Dims {
  width: number;
  height: number;
  pad: Pad;
}

/** Linear map of `domain` onto `range`; a zero-width domain maps to the range start. */
export function linearScale(domain: [number, number], range: [number, number]): Scale {
  const [d0, d1] = domain;
  const [r0, r1] = range;
  const span = d1 - d0;
  if (span === 0) return () => r0;
  return (v) => r0 + ((v - d0) / span) * (r1 - r0);
}

const round = (v: number, digits = 10) => {
  const f = 10 ** digits;
  return Math.round(v * f) / f;
};

/** Round tick values (steps of 1, 2 or 5 × 10^k) covering `min..max` in about `count` steps. */
export function niceTicks(min: number, max: number, count = 4): number[] {
  const span = max - min;
  if (!(span > 0) || count < 1) return [round(min)];
  const raw = span / count;
  const mag = 10 ** Math.floor(Math.log10(raw));
  const step = [1, 2, 5, 10].map((m) => m * mag).find((s) => s >= raw * (1 - 1e-9)) ?? 10 * mag;
  const start = Math.floor(min / step + 1e-9);
  const end = Math.ceil(max / step - 1e-9);
  const ticks: number[] = [];
  for (let i = start; i <= end; i++) ticks.push(round(i * step));
  return ticks;
}

const fmt = (v: number) => String(Math.round(v * 100) / 100);

export interface HealthSample {
  t: number;
  target_fps: number;
  actual_fps: number;
  stalls: number;
  ring_secs: number;
}

export interface FpsPoint {
  x: number;
  y: number;
  /** Seconds since the first sample. */
  secs: number;
  fps: number;
  target: number;
  stalls: number;
}

export interface FpsChart {
  points: FpsPoint[];
  /** Actual fps; a new subpath starts after a gap longer than 2 s. */
  line: string;
  /** Highest target fps in the samples (0 when unknown). */
  target: number;
  targetY: number;
  stalls: { x: number; secs: number; count: number }[];
  x: Scale;
  y: Scale;
  xTicks: number[];
  yTicks: number[];
  xMax: number;
  yMax: number;
}

const GAP_SECS = 2;

/** The 1 Hz fps-over-time chart: actual fps line, target line, stall markers. */
export function buildFpsChart(samples: HealthSample[], dims: Dims): FpsChart {
  const { width, height, pad } = dims;
  const sorted = [...samples].sort((a, b) => a.t - b.t);
  const t0 = sorted.length ? sorted[0].t : 0;
  const xMax = sorted.length ? sorted[sorted.length - 1].t - t0 : 0;
  const target = sorted.reduce((m, s) => Math.max(m, s.target_fps || 0), 0);
  const peak = sorted.reduce((m, s) => Math.max(m, s.actual_fps || 0), 0);
  const yTicks = niceTicks(0, Math.max(peak, target, 1) * 1.05, 4);
  const yMax = yTicks[yTicks.length - 1];
  const xTicks = niceTicks(0, Math.max(xMax, 1), 6);
  const x = linearScale([0, xMax], [pad.left, width - pad.right]);
  const y = linearScale([0, yMax], [height - pad.bottom, pad.top]);

  const points: FpsPoint[] = sorted.map((s) => ({
    x: x(s.t - t0),
    y: y(s.actual_fps || 0),
    secs: s.t - t0,
    fps: s.actual_fps,
    target: s.target_fps,
    stalls: s.stalls,
  }));
  let line = "";
  points.forEach((p, i) => {
    const jump = i === 0 || p.secs - points[i - 1].secs > GAP_SECS;
    line += `${jump ? "M" : "L"}${fmt(p.x)},${fmt(p.y)}`;
  });
  const stalls = points.filter((p) => p.stalls > 0).map((p) => ({ x: p.x, secs: p.secs, count: p.stalls }));
  return { points, line, target, targetY: y(target), stalls, x, y, xTicks, yTicks, xMax, yMax };
}

export interface Bar {
  x: number;
  y: number;
  w: number;
  h: number;
  label: string;
  bucket: number;
  count: number;
}

const BAR_GAP = 2;

/**
 * Bars for the clip-timing gap histogram: `(gap in frame intervals, count)` buckets,
 * where the bucket 30 means "30 or more".
 */
export function histogramBars(hist: [number, number][], dims: Dims): Bar[] {
  const n = hist.length;
  if (n === 0) return [];
  const { width, height, pad } = dims;
  const plotW = width - pad.left - pad.right;
  const plotH = height - pad.top - pad.bottom;
  const w = Math.max(1, (plotW - BAR_GAP * (n - 1)) / n);
  const max = Math.max(1, ...hist.map(([, c]) => c));
  return hist.map(([bucket, count], i) => {
    const h = count > 0 ? Math.max(1, (count / max) * plotH) : 0;
    return {
      x: pad.left + i * (w + BAR_GAP),
      y: pad.top + plotH - h,
      w,
      h,
      label: bucket >= 30 ? `${bucket}+` : String(bucket),
      bucket,
      count,
    };
  });
}

/** An SVG path for a bar whose top corners are rounded by `r` (anchored to the baseline). */
export function roundedTopBar(b: { x: number; y: number; w: number; h: number }, r = 4): string {
  const rr = Math.min(r, b.w / 2, b.h);
  const { x, y, w, h } = b;
  return (
    `M${fmt(x)},${fmt(y + h)}V${fmt(y + rr)}Q${fmt(x)},${fmt(y)} ${fmt(x + rr)},${fmt(y)}` +
    `H${fmt(x + w - rr)}Q${fmt(x + w)},${fmt(y)} ${fmt(x + w)},${fmt(y + rr)}V${fmt(y + h)}Z`
  );
}
