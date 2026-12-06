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

/** Groups by local calendar day, newest day first; order within a day is kept.
 *  Labels: "Today", "Yesterday", then e.g. "Mon 1 Dec". */
export function groupByDay(clips: Clip[], now: Date): DayGroup[] {
  const today = dayKey(now);
  const yesterday = dayKey(new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1));
  const groups = new Map<string, { label: string; start: number; clips: Clip[] }>();
  for (const c of clips) {
    const d = parseSqliteUtc(c.created_at);
    const valid = !Number.isNaN(d.getTime());
    const key = valid ? dayKey(d) : "?";
    let g = groups.get(key);
    if (!g) {
      const label = !valid ? "Unknown date"
        : key === today ? "Today"
        : key === yesterday ? "Yesterday"
        : d.toLocaleDateString(undefined, { weekday: "short", day: "numeric", month: "short" });
      const start = valid ? new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime() : -Infinity;
      g = { label, start, clips: [] };
      groups.set(key, g);
    }
    g.clips.push(c);
  }
  return [...groups.values()]
    .sort((a, b) => b.start - a.start)
    .map(({ label, clips }) => ({ label, clips }));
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
  const t = parseSqliteUtc(c.created_at).getTime();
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
