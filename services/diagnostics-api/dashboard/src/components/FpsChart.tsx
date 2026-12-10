import { useRef, useState, type MouseEvent } from "react";
import { buildFpsChart, type HealthSample } from "../lib/chart";

const W = 760;
const H = 240;
const PAD = { top: 12, right: 16, bottom: 28, left: 40 };

/** Actual fps at 1 Hz, the target as a dashed line, stalls as ticks on the baseline. */
export default function FpsChart({ samples }: { samples: HealthSample[] }) {
  const svg = useRef<SVGSVGElement>(null);
  const [hover, setHover] = useState<number | null>(null);
  if (samples.length === 0) return <div className="empty small">No health samples in this report.</div>;
  const c = buildFpsChart(samples, { width: W, height: H, pad: PAD });
  const base = H - PAD.bottom;

  const onMove = (e: MouseEvent<SVGSVGElement>) => {
    const r = svg.current?.getBoundingClientRect();
    if (!r || c.points.length === 0) return;
    const x = ((e.clientX - r.left) / r.width) * W;
    let best = 0;
    for (let i = 1; i < c.points.length; i++) {
      if (Math.abs(c.points[i].x - x) < Math.abs(c.points[best].x - x)) best = i;
    }
    setHover(best);
  };
  const p = hover !== null ? c.points[hover] : null;
  const below = c.points.filter((pt) => c.target > 0 && pt.fps < c.target * 0.8).length;

  return (
    <div className="chart">
      <div className="legend">
        <span>
          <i className="key key-line" /> Actual fps
        </span>
        {c.target > 0 && (
          <span>
            <i className="key key-target" /> Target {c.target}
          </span>
        )}
        <span>
          <i className="key key-stall" /> Stalls ({c.stalls.reduce((a, s) => a + s.count, 0)})
        </span>
        <span className="muted">
          {samples.length} s sampled{c.target > 0 ? ` · ${below} s below 80% of target` : ""}
        </span>
      </div>
      <div className="chart-box">
        <svg
          ref={svg}
          viewBox={`0 0 ${W} ${H}`}
          className="chart-svg"
          role="img"
          aria-label="Frames per second over time"
          onMouseMove={onMove}
          onMouseLeave={() => setHover(null)}
        >
          {c.yTicks.map((t) => (
            <g key={t}>
              <line x1={PAD.left} x2={W - PAD.right} y1={c.y(t)} y2={c.y(t)} className="grid" />
              <text x={PAD.left - 8} y={c.y(t)} className="tick" textAnchor="end" dominantBaseline="middle">
                {t}
              </text>
            </g>
          ))}
          {c.xTicks
            .filter((t) => t <= c.xMax)
            .map((t) => (
              <text key={t} x={c.x(t)} y={H - 8} className="tick" textAnchor="middle">
                {t}s
              </text>
            ))}
          {c.target > 0 && (
            <line x1={PAD.left} x2={W - PAD.right} y1={c.targetY} y2={c.targetY} className="target" />
          )}
          <path d={c.line} className="series" />
          {c.stalls.map((s) => (
            <line key={s.secs} x1={s.x} x2={s.x} y1={base} y2={base - 10} className="stall" />
          ))}
          {p && (
            <g>
              <line x1={p.x} x2={p.x} y1={PAD.top} y2={base} className="crosshair" />
              <circle cx={p.x} cy={p.y} r={4} className="hover-dot" />
            </g>
          )}
        </svg>
        {p && (
          <div
            className="tooltip"
            style={{ left: `${(p.x / W) * 100}%`, transform: p.x > W * 0.7 ? "translateX(-105%)" : "translateX(8px)" }}
          >
            <b className="mono">{p.secs}s</b>
            <span>
              fps <b className="mono">{p.fps.toFixed(1)}</b>
              {p.target > 0 && <span className="muted"> / {p.target}</span>}
            </span>
            {p.stalls > 0 && (
              <span className="warn-text">
                {p.stalls} stall{p.stalls === 1 ? "" : "s"}
              </span>
            )}
          </div>
        )}
      </div>
    </div>
  );
}
