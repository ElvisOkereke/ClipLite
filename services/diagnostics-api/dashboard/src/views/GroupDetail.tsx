import { useEffect, useState } from "react";
import { api } from "../api";
import { Loading, Panel, Sparkline, StatusChip, useLoad } from "../components/common";
import { dateTime, formatBytes, httpsLink, relativeTime, shortId } from "../lib/format";
import { Link } from "../router";
import { STATUSES, type BreakdownKey, type Breakdowns, type Group, type Status } from "../types";

const BREAKDOWNS: [BreakdownKey, string][] = [
  ["gpu", "GPU"],
  ["driver", "Driver"],
  ["app_version", "App version"],
  ["os_build", "Windows build"],
  ["encoder", "Encoder"],
  ["capture_source", "Capture source"],
  ["hybrid", "GPU setup"],
];

export default function GroupDetail({ id }: { id: string }) {
  const { data, error, setData } = useLoad(() => api.group(id), [id]);
  if (!data) return <Loading error={error} />;
  const { group, breakdowns, reports } = data;
  return (
    <>
      <div className="crumbs">
        <Link href="/">Groups</Link> / <span className="mono">#{group.id}</span>
      </div>
      <div className="page-head">
        <h1>{group.title}</h1>
        <StatusChip status={group.status} fixedIn={group.fixed_in} />
      </div>
      <div className="stats">
        <Stat label="Reports" value={group.report_count} />
        <Stat label="Installs" value={group.install_count} />
        <Stat label="First seen" value={relativeTime(group.first_seen)} title={group.first_seen} />
        <Stat label="Last seen" value={relativeTime(group.last_seen)} title={group.last_seen} />
        <div className="stat">
          <span className="stat-label">Last 14 days</span>
          <Sparkline values={group.trend} width={140} />
        </div>
      </div>
      <div className="grid-2">
        <Panel title="Shared attributes">
          <BreakdownGrid b={breakdowns} />
        </Panel>
        <Triage group={group} onSaved={(g) => setData({ ...data, group: g })} />
      </div>
      <Panel title={`Reports (${reports.length})`}>
        {reports.length === 0 ? (
          <div className="empty small">No completed reports (only repeat pings).</div>
        ) : (
          <div className="table-wrap">
            <table className="table">
              <thead>
                <tr>
                  <th>Received</th>
                  <th>Version</th>
                  <th>Trigger</th>
                  <th>Detail</th>
                  <th>Install</th>
                  <th className="num">Size</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                {reports.map((r) => (
                  <tr key={r.id}>
                    <td title={dateTime(r.created_at)}>
                      <Link href={`/reports/${r.id}`}>{relativeTime(r.created_at)}</Link>
                    </td>
                    <td>
                      <code>{r.app_version}</code>
                    </td>
                    <td className="mono">{r.trigger}</td>
                    <td className="detail-cell">{r.trigger_detail}</td>
                    <td className="mono muted">{shortId(r.install_id)}</td>
                    <td className="num mono">{formatBytes(r.bundle_bytes)}</td>
                    <td>{r.server_redacted && <span className="badge badge-warn">server redacted</span>}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Panel>
    </>
  );
}

function Stat({ label, value, title }: { label: string; value: string | number; title?: string }) {
  return (
    <div className="stat" title={title}>
      <span className="stat-label">{label}</span>
      <span className="stat-value mono">{value}</span>
    </div>
  );
}

/** Each attribute's most common values as share bars; a value every report has is "shared". */
function BreakdownGrid({ b }: { b: Breakdowns }) {
  if (b.total === 0) return <div className="empty small">No completed reports yet.</div>;
  return (
    <div className="breakdowns">
      {BREAKDOWNS.map(([key, label]) => (
        <div key={key} className="breakdown">
          <h3>{label}</h3>
          {b[key].map((c) => {
            const share = c.count / b.total;
            return (
              <div key={c.value} className={`share ${share === 1 ? "all" : ""}`} title={`${c.count} of ${b.total}`}>
                <span className="share-label">{c.value}</span>
                <span className="share-track">
                  <span style={{ width: `${Math.max(2, share * 100)}%` }} />
                </span>
                <span className="share-num mono">{share === 1 ? "all" : `${Math.round(share * 100)}%`}</span>
              </div>
            );
          })}
        </div>
      ))}
      <div className="muted small">Based on the latest {b.total} reports.</div>
    </div>
  );
}

function Triage({ group, onSaved }: { group: Group; onSaved: (g: Group) => void }) {
  const [status, setStatus] = useState<Status>(group.status);
  const [fixedIn, setFixedIn] = useState(group.fixed_in ?? "");
  const [issueUrl, setIssueUrl] = useState(group.issue_url ?? "");
  const [note, setNote] = useState(group.note ?? "");
  const [saving, setSaving] = useState(false);
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  useEffect(() => {
    setStatus(group.status);
    setFixedIn(group.fixed_in ?? "");
    setIssueUrl(group.issue_url ?? "");
    setNote(group.note ?? "");
  }, [group]);
  const dirty =
    status !== group.status ||
    fixedIn !== (group.fixed_in ?? "") ||
    issueUrl !== (group.issue_url ?? "") ||
    note !== (group.note ?? "");

  const save = async () => {
    setSaving(true);
    setMsg(null);
    try {
      const g = await api.patchGroup(group.id, {
        status,
        fixed_in: status === "fixed" ? fixedIn || null : null,
        issue_url: issueUrl || null,
        note: note || null,
      });
      onSaved(g);
      setMsg({ ok: true, text: "Saved" });
    } catch (e) {
      setMsg({ ok: false, text: e instanceof Error ? e.message : String(e) });
    } finally {
      setSaving(false);
    }
  };

  return (
    <Panel title="Triage">
      <div className="form">
        <label>
          <span>Status</span>
          <select value={status} onChange={(e) => setStatus(e.target.value as Status)}>
            {STATUSES.map((s) => (
              <option key={s} value={s}>
                {s[0].toUpperCase() + s.slice(1)}
              </option>
            ))}
          </select>
        </label>
        {status === "fixed" && (
          <label>
            <span>Fixed in version</span>
            <input type="text" value={fixedIn} placeholder="1.5.0" onChange={(e) => setFixedIn(e.target.value)} />
          </label>
        )}
        <label>
          <span>GitHub issue or PR</span>
          <input
            type="text"
            value={issueUrl}
            placeholder="https://github.com/…/issues/123"
            onChange={(e) => setIssueUrl(e.target.value)}
          />
        </label>
        {httpsLink(group.issue_url) && (
          <a className="small" href={httpsLink(group.issue_url)!} target="_blank" rel="noreferrer noopener">
            Open linked issue ↗
          </a>
        )}
        <label>
          <span>Note</span>
          <textarea rows={5} value={note} maxLength={4000} onChange={(e) => setNote(e.target.value)} />
        </label>
        <div className="form-actions">
          {msg && <span className={msg.ok ? "ok-text small" : "error-text small"}>{msg.text}</span>}
          <button className="btn primary" disabled={!dirty || saving} onClick={save}>
            {saving ? "Saving…" : "Save"}
          </button>
        </div>
      </div>
    </Panel>
  );
}
