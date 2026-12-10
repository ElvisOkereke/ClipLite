// Log viewer filtering (pure).

export const LEVELS = ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"] as const;
export type Level = (typeof LEVELS)[number];
export type MinLevel = Level | "ALL";

/** One line as returned by `GET /api/reports/{id}/logs`. */
export interface LogLine {
  n: number;
  ts: string | null;
  level: Level | null;
  msg: string;
  extra?: string;
}

export interface LogFilter {
  query: string;
  minLevel: MinLevel;
}

const rank = (l: Level) => LEVELS.indexOf(l);

/**
 * Lines at or above `minLevel` (`ALL` keeps everything, including lines without a level)
 * whose message or extra fields contain `query` (trimmed, case-insensitive).
 */
export function filterLogs(lines: LogLine[], f: LogFilter): LogLine[] {
  const q = f.query.trim().toLowerCase();
  const min = f.minLevel === "ALL" ? -1 : rank(f.minLevel);
  return lines.filter((l) => {
    if (min >= 0 && (l.level === null || rank(l.level) < min)) return false;
    if (!q) return true;
    return l.msg.toLowerCase().includes(q) || (l.extra ?? "").toLowerCase().includes(q);
  });
}

export function levelCounts(lines: LogLine[]): Record<Level | "OTHER", number> {
  const c: Record<Level | "OTHER", number> = { TRACE: 0, DEBUG: 0, INFO: 0, WARN: 0, ERROR: 0, OTHER: 0 };
  for (const l of lines) c[l.level ?? "OTHER"]++;
  return c;
}

export interface Segment {
  text: string;
  match: boolean;
}

/** Splits `text` around case-insensitive, literal occurrences of `query`. */
export function highlight(text: string, query: string): Segment[] {
  const q = query.trim().toLowerCase();
  if (!q) return [{ text, match: false }];
  const lower = text.toLowerCase();
  const out: Segment[] = [];
  let at = 0;
  for (let i = lower.indexOf(q); i !== -1; i = lower.indexOf(q, at)) {
    if (i > at) out.push({ text: text.slice(at, i), match: false });
    out.push({ text: text.slice(i, i + q.length), match: true });
    at = i + q.length;
  }
  if (at < text.length) out.push({ text: text.slice(at), match: false });
  return out.length ? out : [{ text, match: false }];
}
