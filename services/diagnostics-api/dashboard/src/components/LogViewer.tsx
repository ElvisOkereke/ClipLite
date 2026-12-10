import { useEffect, useMemo, useState } from "react";
import { api } from "../api";
import { filterLogs, highlight, LEVELS, levelCounts, type LogLine, type MinLevel } from "../lib/logs";

/** Lines asked for per request; the server also stops a page at about 1.5 MB. */
const PAGE = 20000;
/** Most lines loaded per file. */
const MAX_LINES = 20000;
/** Most filtered lines rendered at once. */
const RENDER_CAP = 2000;

/** Log files unzipped server-side from the stored bundle, with search and a level filter. */
export default function LogViewer({ reportId }: { reportId: string }) {
  const [files, setFiles] = useState<string[]>([]);
  /** The file asked for (null = the bundle's first log) and the one shown. */
  const [requested, setRequested] = useState<string | null>(null);
  const [file, setFile] = useState<string | null>(null);
  const [lines, setLines] = useState<LogLine[]>([]);
  const [total, setTotal] = useState(0);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const [minLevel, setMinLevel] = useState<MinLevel>("ALL");

  useEffect(() => {
    let live = true;
    (async () => {
      setLoading(true);
      setError(null);
      setLines([]);
      try {
        const first = await api.logs(reportId, requested, 0, PAGE);
        if (!live) return;
        setFiles(first.files);
        setFile(first.file);
        setTotal(first.total);
        let acc = first.lines;
        setLines(acc);
        let next = first.next_offset;
        while (live && next !== null && acc.length < MAX_LINES) {
          const page = await api.logs(reportId, first.file, next, PAGE);
          if (page.lines.length === 0) break;
          acc = acc.concat(page.lines);
          next = page.next_offset;
          if (live) setLines(acc);
        }
      } catch (e) {
        if (live) setError(e instanceof Error ? e.message : String(e));
      } finally {
        if (live) setLoading(false);
      }
    })();
    return () => {
      live = false;
    };
  }, [reportId, requested]);

  const shown = useMemo(() => filterLogs(lines, { query, minLevel }), [lines, query, minLevel]);
  const counts = useMemo(() => levelCounts(lines), [lines]);

  return (
    <div className="logs">
      <div className="log-toolbar">
        <div className="tabs" role="tablist">
          {files.map((f) => (
            <button
              key={f}
              role="tab"
              aria-selected={f === file}
              className={`tab ${f === file ? "active" : ""}`}
              onClick={() => f !== file && setRequested(f)}
            >
              {f.replace(/^logs\//, "")}
            </button>
          ))}
        </div>
        <span className="spacer" />
        <input
          type="search"
          placeholder="Search messages…"
          value={query}
          onChange={(e) => setQuery(e.target.value)}
          className="log-search"
          aria-label="Search log lines"
        />
        <select value={minLevel} onChange={(e) => setMinLevel(e.target.value as MinLevel)} aria-label="Minimum level">
          <option value="ALL">All levels</option>
          {[...LEVELS].reverse().map((l) => (
            <option key={l} value={l}>
              {l === "ERROR" ? "ERROR only" : `${l} and above`}
            </option>
          ))}
        </select>
      </div>
      <div className="log-meta muted small">
        {error ? (
          <span className="error-text">Could not load logs: {error}</span>
        ) : (
          <>
            {shown.length} of {lines.length} lines
            {total > lines.length && !loading && ` (first ${lines.length} of ${total} loaded)`}
            {loading && " · loading…"} · <span className="lvl lvl-ERROR">{counts.ERROR} error</span>{" "}
            <span className="lvl lvl-WARN">{counts.WARN} warn</span>
          </>
        )}
      </div>
      <div className="log-lines mono" role="log">
        {shown.slice(0, RENDER_CAP).map((l) => (
          <div key={l.n} className={`log-line ${l.level ? `is-${l.level}` : ""}`}>
            <span className="ln">{l.n}</span>
            <span className="ts">{l.ts ? l.ts.replace(/^\d{4}-\d{2}-\d{2}T/, "").replace(/Z$/, "") : ""}</span>
            <span className={`lvl lvl-${l.level ?? "OTHER"}`}>{l.level ?? ""}</span>
            <span className="msg">
              {highlight(l.msg, query).map((s, i) => (s.match ? <mark key={i}>{s.text}</mark> : s.text))}
              {l.extra && (
                <span className="extra">
                  {" "}
                  {highlight(l.extra, query).map((s, i) => (s.match ? <mark key={i}>{s.text}</mark> : s.text))}
                </span>
              )}
            </span>
          </div>
        ))}
        {shown.length > RENDER_CAP && (
          <div className="empty small">Showing the first {RENDER_CAP} matches; refine the search to see more.</div>
        )}
        {!loading && !error && files.length === 0 && <div className="empty small">This bundle has no log files.</div>}
      </div>
    </div>
  );
}
