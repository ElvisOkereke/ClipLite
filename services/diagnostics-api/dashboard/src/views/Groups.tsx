import { useState } from "react";
import { api } from "../api";
import { Loading, Sparkline, StatusChip, useLoad } from "../components/common";
import { relativeTime } from "../lib/format";
import { Link } from "../router";
import { STATUSES } from "../types";

const SINCE: [string, string, number | null][] = [
  ["all", "All time", null],
  ["1d", "Last 24 h", 1],
  ["7d", "Last 7 days", 7],
  ["30d", "Last 30 days", 30],
];

function sinceIso(key: string): string | undefined {
  const days = SINCE.find(([k]) => k === key)?.[2];
  return days ? new Date(Date.now() - days * 86_400_000).toISOString() : undefined;
}

export default function Groups() {
  const [status, setStatus] = useState("");
  const [since, setSince] = useState("all");
  const { data, error } = useLoad(() => api.groups({ status, since: sinceIso(since) }), [status, since]);

  return (
    <>
      <div className="page-head">
        <h1>Groups</h1>
        <div className="filters">
          <label>
            <span>Status</span>
            <select value={status} onChange={(e) => setStatus(e.target.value)}>
              <option value="">Any</option>
              {STATUSES.map((s) => (
                <option key={s} value={s}>
                  {s[0].toUpperCase() + s.slice(1)}
                </option>
              ))}
            </select>
          </label>
          <label>
            <span>Last seen</span>
            <select value={since} onChange={(e) => setSince(e.target.value)}>
              {SINCE.map(([k, label]) => (
                <option key={k} value={k}>
                  {label}
                </option>
              ))}
            </select>
          </label>
        </div>
      </div>
      {!data ? (
        <Loading error={error} />
      ) : data.length === 0 ? (
        <div className="empty">No groups match. Reports appear here once an install sends one.</div>
      ) : (
        <div className="table-wrap">
          <table className="table">
            <thead>
              <tr>
                <th>Title</th>
                <th>Status</th>
                <th className="num">Reports</th>
                <th className="num">Installs</th>
                <th>Last seen</th>
                <th>Versions</th>
                <th>14-day trend</th>
              </tr>
            </thead>
            <tbody>
              {data.map((g) => (
                <tr key={g.id}>
                  <td className="title-cell">
                    <Link href={`/groups/${g.id}`}>{g.title}</Link>
                    {g.issue_url && <span className="muted small"> · linked</span>}
                  </td>
                  <td>
                    <StatusChip status={g.status} fixedIn={g.fixed_in} />
                  </td>
                  <td className="num mono">{g.report_count}</td>
                  <td className="num mono">{g.install_count}</td>
                  <td title={g.last_seen}>{relativeTime(g.last_seen)}</td>
                  <td>
                    <div className="versions">
                      {g.versions.slice(-3).map((v) => (
                        <code key={v}>{v}</code>
                      ))}
                      {g.versions.length > 3 && <span className="muted small">+{g.versions.length - 3}</span>}
                    </div>
                  </td>
                  <td>
                    <Sparkline values={g.trend} />
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </>
  );
}
