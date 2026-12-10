import { useState } from "react";
import { histogramBars, roundedTopBar } from "../lib/chart";
import type { ClipTiming } from "../types";
import { Facts } from "./common";

const W = 760;
const H = 200;
const PAD = { top: 12, right: 8, bottom: 26, left: 8 };

/** The saved clip's frame-gap histogram (gap measured in frame intervals). */
export default function TimingHistogram({ timing }: { timing: ClipTiming | null }) {
  const [hover, setHover] = useState<number | null>(null);
  if (!timing) return <div className="empty small">No clip timing in this report (no clip was saved).</div>;
  const bars = histogramBars(timing.gap_histogram, { width: W, height: H, pad: PAD });
  const b = hover !== null ? bars[hover] : null;
  const ratio = timing.nominal_fps > 0 ? (timing.actual_fps / timing.nominal_fps) * 100 : 0;
  return (
    <div className="chart">
      <Facts
        rows={[
          ["Nominal fps", <span className="mono">{timing.nominal_fps.toFixed(2)}</span>],
          ["Actual fps", <span className="mono">{timing.actual_fps.toFixed(2)} ({ratio.toFixed(0)}%)</span>],
          ["Frames", <span className="mono">{timing.frames}</span>],
          ["Span", <span className="mono">{timing.span_s.toFixed(1)} s</span>],
          [
            "Largest gaps",
            <span className="mono">
              {timing.largest_gaps_ms.length ? timing.largest_gaps_ms.map((g) => `${g.toFixed(0)} ms`).join(", ") : "—"}
            </span>,
          ],
        ]}
      />
      {bars.length === 0 ? (
        <div className="empty small">Empty histogram.</div>
      ) : (
        <div className="chart-box">
          <svg viewBox={`0 0 ${W} ${H}`} className="chart-svg" role="img" aria-label="Frame gap histogram">
            <line x1={PAD.left} x2={W - PAD.right} y1={H - PAD.bottom} y2={H - PAD.bottom} className="axis" />
            {bars.map((bar, i) => (
              <g key={bar.bucket} onMouseEnter={() => setHover(i)} onMouseLeave={() => setHover(null)}>
                <rect x={bar.x} y={PAD.top} width={bar.w} height={H - PAD.top - PAD.bottom} fill="transparent" />
                {bar.h > 0 && (
                  <path
                    d={roundedTopBar(bar)}
                    className={`bar ${bar.bucket > 1 ? "bar-gap" : ""} ${hover === i ? "bar-hover" : ""}`}
                  />
                )}
                {(bars.length <= 16 || i % Math.ceil(bars.length / 16) === 0 || i === bars.length - 1) && (
                  <text x={bar.x + bar.w / 2} y={H - 8} className="tick" textAnchor="middle">
                    {bar.label}
                  </text>
                )}
              </g>
            ))}
          </svg>
          {b && (
            <div
              className="tooltip"
              style={{
                left: `${((b.x + b.w / 2) / W) * 100}%`,
                transform: b.x > W * 0.7 ? "translateX(-105%)" : "translateX(8px)",
              }}
            >
              <span>
                gap <b className="mono">{b.label}</b> frame interval{b.label === "1" ? "" : "s"}
              </span>
              <span>
                <b className="mono">{b.count}</b> frames
              </span>
            </div>
          )}
          <div className="muted small">
            Gap between consecutive frames, in frame intervals. 1 is on time; anything higher is a dropped or late
            frame.
          </div>
        </div>
      )}
    </div>
  );
}
