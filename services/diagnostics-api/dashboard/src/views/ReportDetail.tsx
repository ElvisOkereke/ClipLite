import { api } from "../api";
import { Facts, Loading, Panel, useLoad } from "../components/common";
import FpsChart from "../components/FpsChart";
import LogViewer from "../components/LogViewer";
import TimingHistogram from "../components/TimingHistogram";
import { dateTime, formatBytes, shortId } from "../lib/format";
import { Link } from "../router";

export default function ReportDetail({ id }: { id: string }) {
  const { data: r, error } = useLoad(() => api.report(id), [id]);
  if (!r) return <Loading error={error} />;
  const m = r.manifest;
  const sys = m.system;
  const ready = r.state !== "pending";
  return (
    <>
      <div className="crumbs">
        <Link href="/">Groups</Link> / <Link href={`/groups/${r.group_id}`}>{r.group_title}</Link> /{" "}
        <span className="mono">{shortId(r.id)}</span>
      </div>
      <div className="page-head">
        <h1>
          <span className="mono">{m.trigger.kind}</span> report
        </h1>
        {ready ? (
          <a className="btn primary" href={api.downloadUrl(r.id)} rel="noreferrer">
            Download bundle ({formatBytes(r.bundle_bytes)})
          </a>
        ) : (
          <span className="badge">upload pending</span>
        )}
      </div>
      {r.server_redacted && (
        <div className="banner banner-warn" role="status">
          The server found and redacted something the client scrubber missed in this report. Check the bundle and
          fix the client-side scrubber.
        </div>
      )}
      <div className="grid-3">
        <Panel title="Trigger">
          <Facts
            rows={[
              ["Kind", <span className="mono">{m.trigger.kind}</span>],
              ["Detail", m.trigger.detail || "—"],
              ["Note", m.note || "—"],
              ["Created", dateTime(m.created_at)],
              ["Received", dateTime(r.created_at)],
              ["App", <span className="mono">{r.app_version} ({r.git_sha})</span>],
              ["Install", <span className="mono">{shortId(r.install_id)}</span>],
            ]}
          />
        </Panel>
        <Panel title="System">
          <Facts
            rows={[
              ["Windows", <span className="mono">{sys.os_build}</span>],
              ["CPU", sys.cpu],
              ["RAM", <span className="mono">{(sys.ram_mb / 1024).toFixed(1)} GB</span>],
              [
                "GPUs",
                <ul className="plain">
                  {sys.gpus.map((g, i) => (
                    <li key={i}>
                      {g.name} <span className="muted mono">{g.driver_version}</span>
                      {g.drives_display && <span className="badge">display</span>}
                    </li>
                  ))}
                </ul>,
              ],
              [
                "Displays",
                <ul className="plain">
                  {sys.displays.map((d, i) => (
                    <li key={i} className="mono">
                      {d.width}×{d.height} @ {d.refresh_hz.toFixed(0)} Hz, {Math.round(d.scale * 100)}%
                      {d.primary ? " (primary)" : ""}
                    </li>
                  ))}
                  {sys.displays.length === 0 && <li className="muted">—</li>}
                </ul>,
              ],
              ["Hybrid", sys.hybrid ? "yes" : "no"],
              [
                "Encoder",
                <span className="mono">
                  {sys.encoder_used}
                  {sys.encoder_detected !== sys.encoder_used && ` (detected ${sys.encoder_detected})`}
                </span>,
              ],
              ["Capture", <span className="mono">{sys.capture_source}</span>],
            ]}
          />
        </Panel>
        <Panel title="Settings">
          <pre className="json">{JSON.stringify(m.settings, null, 2)}</pre>
        </Panel>
      </div>
      <Panel title="Frames per second">
        <FpsChart samples={m.health ?? []} />
      </Panel>
      <Panel title="Clip timing">
        <TimingHistogram timing={m.clip_timing} />
      </Panel>
      <Panel title="Logs">
        {ready ? <LogViewer reportId={r.id} /> : <div className="empty small">The bundle has not been uploaded yet.</div>}
      </Panel>
    </>
  );
}
