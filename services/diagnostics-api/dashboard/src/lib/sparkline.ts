// Pure geometry for the 14-day trend sparkline.

export interface Pt {
  x: number;
  y: number;
}

const clean = (v: number) => (Number.isFinite(v) && v > 0 ? v : 0);

/** Points for `values` in a `width`×`height` box inset by `pad`; zero sits on the baseline. */
export function sparklinePoints(values: number[], width: number, height: number, pad = 1): Pt[] {
  const vs = values.map(clean);
  const n = vs.length;
  if (n === 0) return [];
  const max = Math.max(...vs);
  const base = height - pad;
  const span = height - 2 * pad;
  return vs.map((v, i) => ({
    x: n === 1 ? width / 2 : pad + (i * (width - 2 * pad)) / (n - 1),
    y: max === 0 ? base : base - (v / max) * span,
  }));
}

const fmt = (v: number) => String(Math.round(v * 100) / 100);

/** An SVG path through [`sparklinePoints`]; empty for no data. */
export function sparklinePath(values: number[], width: number, height: number, pad = 1): string {
  return sparklinePoints(values, width, height, pad)
    .map((p, i) => `${i === 0 ? "M" : "L"}${fmt(p.x)},${fmt(p.y)}`)
    .join("");
}
