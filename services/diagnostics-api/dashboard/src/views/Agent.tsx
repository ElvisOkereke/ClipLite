import { api } from "../api";
import { Loading, Panel, useLoad } from "../components/common";
import { dateTime, relativeTime } from "../lib/format";
import type { AgentRun, AgentRuns } from "../types";

const usd = (n: number | null | undefined) => (n == null ? "—" : `$${n.toFixed(2)}`);

/** The PR number when `url` is exactly a pull request URL on `repo`, else null. */
export function prNumber(url: string | null, repo: string): string | null {
  if (!url) return null;
  const escaped = repo.replace(/[.*+?^${}()|[\]\\/-]/g, "\\$&");
  return new RegExp(`^https://github\\.com/${escaped}/pull/(\\d+)$`).exec(url)?.[1] ?? null;
}

function Outcome({ run }: { run: AgentRun }) {
  if (run.in_flight) return <span className="badge badge-warn">running</span>;
  return run.outcome ? <span className="badge">{run.outcome}</span> : <span className="muted">—</span>;
}

export function AgentView({ data }: { data: AgentRuns }) {
  const { spent_usd: spent, cap_usd: cap, github_repo: repo } = data;
  const pct = cap > 0 ? Math.min(100, Math.max(0, (spent / cap) * 100)) : spent > 0 ? 100 : 0;
  const over = spent > cap;
  const tone = over ? "over" : pct >= 80 ? "warn" : "";
  return (
    <>
      <div className="page-head">
        <h1>Agent</h1>
      </div>
      <Panel title={`Spend, ${data.month} (UTC)`}>
        <div className="spend">
          <div className="spend-figures">
            <span className="stat-value mono">{usd(spent)}</span>
            <span className="muted">of {usd(cap)} monthly cap</span>
            {over && <span className="error-text small">over cap</span>}
          </div>
          <div
            className="spend-track"
            role="progressbar"
            aria-label="Month-to-date agent spend"
            aria-valuemin={0}
            aria-valuemax={100}
            aria-valuenow={Math.round(pct)}
          >
            <div className={`spend-fill ${tone}`} style={{ width: `${pct}%` }} />
          </div>
          <span className="muted small">Includes budget reserved by runs still in flight.</span>
        </div>
      </Panel>
      {data.runs.length === 0 ? (
        <div className="empty">No agent runs yet.</div>
      ) : (
        <div className="table-wrap">
          <table className="table">
            <thead>
              <tr>
                <th>Started</th>
                <th>Issue</th>
                <th>Label</th>
                <th>Outcome</th>
                <th>PR</th>
                <th className="num">Cost</th>
                <th className="num">Requests</th>
                <th>Model</th>
              </tr>
            </thead>
            <tbody>
              {data.runs.map((r) => {
                const pr = prNumber(r.pr_url, repo);
                return (
                  <tr key={r.id}>
                    <td title={dateTime(r.started_at)}>{relativeTime(r.started_at)}</td>
                    <td>
                      <a href={`https://github.com/${repo}/issues/${r.issue_number}`} target="_blank" rel="noreferrer">
                        #{r.issue_number}
                      </a>
                    </td>
                    <td>
                      <code>{r.label}</code>
                    </td>
                    <td>
                      <Outcome run={r} />
                    </td>
                    <td>
                      {pr ? (
                        <a href={`https://github.com/${repo}/pull/${pr}`} target="_blank" rel="noreferrer">
                          #{pr}
                        </a>
                      ) : r.pr_url ? (
                        <span className="muted">{r.pr_url}</span>
                      ) : (
                        <span className="muted">—</span>
                      )}
                    </td>
                    <td className="num mono">
                      {usd(r.est_usd)}
                      {r.cap_usd != null && <span className="muted small"> / {usd(r.cap_usd)}</span>}
                    </td>
                    <td className="num mono">{r.llm_requests}</td>
                    <td className="mono small">{r.model}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      )}
    </>
  );
}

export default function Agent() {
  const { data, error } = useLoad(() => api.agentRuns(), []);
  return data ? <AgentView data={data} /> : <Loading error={error} />;
}
