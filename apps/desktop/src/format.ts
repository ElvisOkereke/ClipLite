/** Display formatting for clocks, sizes and times (pure; unit-tested in format.test.ts). */

const pad2 = (n: number) => String(n).padStart(2, "0");

/** `"m:ss"`, or `"h:mm:ss"` from one hour up. Fractions are dropped. */
export function formatClock(secs: number): string {
  const t = Number.isFinite(secs) && secs > 0 ? Math.floor(secs) : 0;
  const h = Math.floor(t / 3600);
  const m = Math.floor((t % 3600) / 60);
  const s = t % 60;
  return h > 0 ? `${h}:${pad2(m)}:${pad2(s)}` : `${m}:${pad2(s)}`;
}

const UNITS = ["B", "KB", "MB", "GB", "TB"];

/** Base 1024: `"512 KB"`, `"41 MB"`, `"1.9 GB"`. One decimal below 10, whole numbers from 10 up. */
export function formatBytes(n: number): string {
  let v = Number.isFinite(n) && n > 0 ? n : 0;
  let u = 0;
  // Round to what will be shown first, so 1023.6 KB reads "1.0 MB" and 9.96 MB "10 MB".
  const shown = (x: number, unit: number) => (unit === 0 || x >= 9.95 ? Math.round(x) : Math.round(x * 10) / 10);
  while (shown(v, u) >= 1024 && u < UNITS.length - 1) { v /= 1024; u++; }
  const r = shown(v, u);
  if (u === 0) return `${r} B`;
  return `${r < 10 ? r.toFixed(1) : String(r)} ${UNITS[u]}`;
}

/** SQLite `datetime('now')` text (`"2026-12-06 17:24:18"`) is UTC without a zone marker. */
export function parseSqliteUtc(s: string): Date {
  const iso = s.trim().replace(" ", "T");
  return new Date(/[zZ]|[+-]\d\d:?\d\d$/.test(iso) ? iso : `${iso}Z`);
}

/** Local wall-clock time of a stored UTC timestamp, as `"12:24"`.
 *  `now` is accepted so callers can later vary the format by distance. */
export function formatLocalTime(utcSqlite: string, _now: Date): string {
  const d = parseSqliteUtc(utcSqlite);
  if (Number.isNaN(d.getTime())) return "";
  return `${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}
