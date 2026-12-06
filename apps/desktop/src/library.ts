/** Pure library helpers: titles, day grouping, filter, sort, counts (unit-tested in library.test.ts). */
import type { Clip } from "./types";
import { formatLocalTime, parseSqliteUtc } from "./format";

export type LibraryViewKind = "all" | "replay" | "recording" | "favorites";
export type SortKey = "newest" | "longest" | "largest";

export interface ClipFilter {
  view: LibraryViewKind;
  /** Source app display name; "Desktop" matches clips with no app. */
  app?: string;
  /** Parent directory of the clip file, as in `storage_summary`. */
  folder?: string;
  query: string;
}

export interface DayGroup { label: string; clips: Clip[] }

export interface Counts {
  all: number;
  replay: number;
  recording: number;
  favorites: number;
  apps: Record<string, number>;
}

export const DESKTOP = "Desktop";

export const appName = (c: Clip) => c.app ?? DESKTOP;

/** The parent directory of a path (either slash), like Rust's `Path::parent`. */
export const parentDir = (p: string) => p.replace(/[\\/][^\\/]*$/, "");

/** The custom title, or `"{App} · {local HH:MM}"`. */
export function displayTitle(c: Clip, now: Date): string {
  return c.title ?? `${appName(c)} · ${formatLocalTime(c.created_at, now)}`;
}

const dayKey = (d: Date) => `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;

export const isSameLocalDay = (a: Date, b: Date) => dayKey(a) === dayKey(b);

// Parsed once per clip object (rows are reused across refreshes, see mergeClips).
const parsed = new WeakMap<Clip, Date>();
/** The clip's stored UTC time as a Date (cached). */
export function clipDate(c: Clip): Date {
  let d = parsed.get(c);
  if (!d) { d = parseSqliteUtc(c.created_at); parsed.set(c, d); }
  return d;
}

function labelFor(d: Date, now: Date): string {
  if (Number.isNaN(d.getTime())) return "Unknown date";
  if (isSameLocalDay(d, now)) return "Today";
  if (isSameLocalDay(d, new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1))) return "Yesterday";
  return d.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" });
}

/** "Today", "Yesterday", or e.g. "Mon 1 Dec" for a stored UTC timestamp, in local time. */
export const dayLabel = (utcSqlite: string, now: Date) => labelFor(parseSqliteUtc(utcSqlite), now);

/** Groups by local calendar day, newest day first; order within a day is kept.
 *  Labels: "Today", "Yesterday", then e.g. "Mon 1 Dec". */
export function groupByDay(clips: Clip[], now: Date): DayGroup[] {
  const groups = new Map<string, { label: string; start: number; clips: Clip[] }>();
  for (const c of clips) {
    const d = clipDate(c);
    const valid = !Number.isNaN(d.getTime());
    const key = valid ? dayKey(d) : "?";
    let g = groups.get(key);
    if (!g) {
      const start = valid ? new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime() : -Infinity;
      g = { label: labelFor(d, now), start, clips: [] };
      groups.set(key, g);
    }
    g.clips.push(c);
  }
  return [...groups.values()]
    .sort((a, b) => b.start - a.start)
    .map(({ label, clips }) => ({ label, clips }));
}

const sameRow = (a: Clip, b: Clip) =>
  (Object.keys(b) as (keyof Clip)[]).every(k => a[k] === b[k]) && Object.keys(a).length === Object.keys(b).length;

/** The new list, reusing the previous object for every unchanged row (and the
 *  previous array when nothing changed), so memoized cards don't re-render. */
export function mergeClips(prev: Clip[], next: Clip[]): Clip[] {
  const old = new Map(prev.map(c => [c.id, c]));
  let same = prev.length === next.length;
  const out = next.map((n, i) => {
    const o = old.get(n.id);
    const keep = o !== undefined && sameRow(o, n) ? o : n;
    if (keep !== prev[i]) same = false;
    return keep;
  });
  return same ? prev : out;
}

function matchesView(c: Clip, view: LibraryViewKind): boolean {
  switch (view) {
    case "all": return true;
    case "replay": return c.kind === "replay";
    case "recording": return c.kind === "recording" || c.kind === "export";
    case "favorites": return c.favorite;
  }
}

/** View, app and folder filters plus a case-insensitive search over title, filename, tags and app. */
export function filterClips(clips: Clip[], f: ClipFilter): Clip[] {
  const q = f.query.trim().toLowerCase();
  return clips.filter(c =>
    matchesView(c, f.view)
    && (f.app === undefined || appName(c) === f.app)
    && (f.folder === undefined || parentDir(c.filepath) === f.folder)
    && (q === "" || [c.title ?? "", c.filename, c.tags, appName(c)].some(s => s.toLowerCase().includes(q))),
  );
}

const time = (c: Clip) => {
  const t = clipDate(c).getTime();
  return Number.isNaN(t) ? -Infinity : t;
};

/** A sorted copy. Ties fall back to newest first. */
export function sortClips(clips: Clip[], by: SortKey): Clip[] {
  const newest = (a: Clip, b: Clip) => time(b) - time(a) || b.id - a.id;
  const cmp = by === "longest" ? (a: Clip, b: Clip) => b.duration_s - a.duration_s || newest(a, b)
    : by === "largest" ? (a: Clip, b: Clip) => b.filesize_b - a.filesize_b || newest(a, b)
    : newest;
  return [...clips].sort(cmp);
}

/** Sidebar counts; "recording" includes exports, like the Recordings view. */
export function counts(clips: Clip[]): Counts {
  const out: Counts = { all: clips.length, replay: 0, recording: 0, favorites: 0, apps: {} };
  for (const c of clips) {
    if (c.kind === "replay") out.replay++;
    else out.recording++;
    if (c.favorite) out.favorites++;
    const a = appName(c);
    out.apps[a] = (out.apps[a] ?? 0) + 1;
  }
  return out;
}
