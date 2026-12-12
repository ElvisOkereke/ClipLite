import { useEffect, useState, type ReactNode } from "react";
import { sparklinePath, sparklinePoints } from "../lib/sparkline";
import type { Status } from "../types";

const STATUS_LABEL: Record<Status, string> = {
  new: "New",
  investigating: "Investigating",
  known: "Known",
  fixed: "Fixed",
  regressed: "Regressed",
};

/** Status chip: always a text label, colour is only a second cue. */
export function StatusChip({ status, fixedIn }: { status: Status; fixedIn?: string | null }) {
  return (
    <span className={`chip chip-${status}`}>
      <i aria-hidden />
      {STATUS_LABEL[status] ?? status}
      {status === "fixed" && fixedIn ? <span className="mono"> in {fixedIn}</span> : null}
    </span>
  );
}

export function Panel({ title, actions, children, className = "" }: {
  title: ReactNode;
  actions?: ReactNode;
  children: ReactNode;
  className?: string;
}) {
  return (
    <section className={`panel ${className}`}>
      <header className="panel-head">
        <h2>{title}</h2>
        {actions && <div className="panel-actions">{actions}</div>}
      </header>
      <div className="panel-body">{children}</div>
    </section>
  );
}

/** Label/value rows for manifest panels. */
export function Facts({ rows }: { rows: [string, ReactNode][] }) {
  return (
    <dl className="facts">
      {rows.map(([k, v]) => (
        <div key={k}>
          <dt>{k}</dt>
          <dd>{v}</dd>
        </div>
      ))}
    </dl>
  );
}

const DAY_MS = 86_400_000;

/** 14-day trend: a 2px line with a hover readout per day. */
export function Sparkline({ values, width = 120, height = 28 }: { values: number[]; width?: number; height?: number }) {
  const [hover, setHover] = useState<number | null>(null);
  const pts = sparklinePoints(values, width, height, 3);
  const total = values.reduce((a, b) => a + b, 0);
  const today = Date.now();
  const dayLabel = (i: number) =>
    new Date(today - (values.length - 1 - i) * DAY_MS).toISOString().slice(5, 10);
  const slot = values.length ? width / values.length : width;
  return (
    <span className="spark">
      <svg
        width={width}
        height={height}
        viewBox={`0 0 ${width} ${height}`}
        role="img"
        aria-label={`${total} reports in the last ${values.length} days`}
        onMouseLeave={() => setHover(null)}
      >
        <line x1={0} x2={width} y1={height - 3} y2={height - 3} className="spark-base" />
        <path d={sparklinePath(values, width, height, 3)} className="spark-line" />
        {hover !== null && pts[hover] && <circle cx={pts[hover].x} cy={pts[hover].y} r={3} className="spark-dot" />}
        {values.map((_, i) => (
          <rect
            key={i}
            x={i * slot}
            y={0}
            width={slot}
            height={height}
            fill="transparent"
            onMouseEnter={() => setHover(i)}
          />
        ))}
      </svg>
      <span className="spark-read mono">
        {hover !== null ? `${dayLabel(hover)}: ${values[hover]}` : `${total} / 14d`}
      </span>
    </span>
  );
}

/** Loads `load()` once per `deps`; exposes data, error and a reload. */
export function useLoad<T>(load: () => Promise<T>, deps: unknown[]) {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [tick, setTick] = useState(0);
  useEffect(() => {
    let live = true;
    setError(null);
    load().then(
      (d) => live && setData(d),
      (e: unknown) => live && setError(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      live = false;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [...deps, tick]);
  return { data, error, reload: () => setTick((t) => t + 1), setData };
}

export function Loading({ error }: { error?: string | null }) {
  return error ? <div className="empty error">Could not load: {error}</div> : <div className="empty">Loading…</div>;
}
