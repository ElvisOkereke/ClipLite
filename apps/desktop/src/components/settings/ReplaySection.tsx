import { REPLAY_OPTIONS, replayTargetSecs } from "../../replay";
import type { Settings } from "../../types";
import type { SectionProps } from "./types";

export const FIELDS: (keyof Settings)[] = [
  "replay_buffer_duration_secs", "max_replay_buffer_size_mb", "replay_clear_after_save",
];

export function ReplaySection({ s, update }: SectionProps) {
  return (
    <section className="settings-section" aria-labelledby="set-replay">
      <h3 id="set-replay">Replay buffer</h3>
      <div className="card">
        <div className="form-row">
          <label className="form-label" htmlFor="set-replay-len"
            title="Keep a rolling buffer of recent footage; Save clip keeps the last few minutes.">Length</label>
          <select id="set-replay-len" value={replayTargetSecs(s.replay_buffer_duration_secs)}
            onChange={e => update("replay_buffer_duration_secs", +e.target.value)}>
            {REPLAY_OPTIONS.map(o => <option key={o.secs} value={o.secs}>{o.label}</option>)}
          </select>
        </div>

        <div className="form-row">
          <label className="form-label" htmlFor="set-replay-cap"
            title="Maximum size of the temporary buffer files. Oldest files are cleaned up when exceeded. 0 uses the default (512 MB); the buffer is always bounded.">
            Max buffer size
          </label>
          <input id="set-replay-cap" type="number" min={0} max={10000} step={50} style={{ width: 90 }}
            value={s.max_replay_buffer_size_mb}
            onChange={e => update("max_replay_buffer_size_mb", Math.max(0, +e.target.value))} />
          <span className="form-hint" style={{ margin: 0 }}>MB (0 = default, 512 MB)</span>
        </div>

        <div className="form-row">
          <label className="form-label" htmlFor="set-replay-after"
            title="What happens to the buffered footage once a clip is saved.">After saving a clip</label>
          <select id="set-replay-after" value={s.replay_clear_after_save ? "clear" : "keep"}
            onChange={e => update("replay_clear_after_save", e.target.value === "clear")}>
            <option value="clear">Start fresh (clear the buffer)</option>
            <option value="keep">Keep rolling (next clip may overlap)</option>
          </select>
        </div>
      </div>
    </section>
  );
}
