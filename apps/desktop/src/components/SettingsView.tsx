import { useEffect, useState } from "react";
import { open } from "@tauri-apps/plugin-dialog";
import type { MonitorInfo, Settings } from "../types";
import { HotkeyRecorder } from "./HotkeyRecorder";
import { FPS_OPTIONS, QUALITY_PRESETS } from "../types";
import { getMonitors } from "../api";
import { REPLAY_OPTIONS, replayTargetSecs } from "../replay";

interface Props {
  settings: Settings;
  onSave: (s: Settings) => void | Promise<void>;
  /** False until the real settings arrived (never save the placeholder). */
  ready?: boolean;
  /** Encoder detected at startup ("auto" resolves to this). */
  hwEncoder?: string;
  /** The monitor can't change mid-recording. */
  recording?: boolean;
  /** Reports whether the form holds edits that weren't saved. */
  onDirtyChange?: (dirty: boolean) => void;
}

export function SettingsView({ settings, onSave, ready = true, hwEncoder, recording = false, onDirtyChange }: Props) {
  const [appliedTick, setAppliedTick] = useState(0);
  const [s, setS] = useState<Settings>({ ...settings });
  // What the form last matched on disk: its opening copy, then each saved draft.
  const [baseline, setBaseline] = useState<Settings>(s);
  const dirty = JSON.stringify(s) !== JSON.stringify(baseline);
  useEffect(() => { onDirtyChange?.(dirty); }, [dirty, onDirtyChange]);
  useEffect(() => () => onDirtyChange?.(false), [onDirtyChange]);
  const [monitors, setMonitors] = useState<MonitorInfo[]>([]);
  useEffect(() => { getMonitors().then(setMonitors).catch(() => {}); }, []);

  const update = (key: keyof Settings, value: any) =>
    setS(prev => ({ ...prev, [key]: value }));

  const updateHotkey = (action: string, value: string) =>
    setS(prev => ({ ...prev, hotkeys: { ...prev.hotkeys, [action]: value } }));

  const browseOutputDir = async () => {
    const dir = await open({ directory: true, defaultPath: s.output_dir });
    if (dir) update("output_dir", dir);
  };

  const browseReplayDir = async () => {
    const dir = await open({ directory: true, defaultPath: s.replay_output_dir || s.output_dir });
    if (dir) update("replay_output_dir", dir);
  };

  const qualityIdx = QUALITY_PRESETS.findIndex(p => p.crf === s.default_quality_crf);

  return (
    <div>
      {/* General */}
      <div className="settings-section">
        <h3>General</h3>
        <div className="card">
          <div className="form-row">
            <span className="form-label">Output folder</span>
            <input type="text" value={s.output_dir} onChange={e => update("output_dir", e.target.value)} style={{ flex: 1 }} />
            <button className="btn btn-secondary btn-sm" style={{ marginLeft: 6 }} onClick={browseOutputDir}>Browse</button>
          </div>

          <div className="form-row">
            <span className="form-label">Filename</span>
            <input type="text" value={s.filename_template} onChange={e => update("filename_template", e.target.value)} />
          </div>

          <div className="form-row">
            <span className="form-label">Monitor</span>
            <select value={s.selected_monitor ?? 0} disabled={recording}
              onChange={e => update("selected_monitor", +e.target.value)}>
              {monitors.length > 0
                ? monitors.map((m, i) => <option key={i} value={i}>{m.name || `Display ${i + 1}`} ({m.width}×{m.height})</option>)
                : <option value={0}>Display 1 (1920×1080)</option>}
            </select>
          </div>

          <div className="form-row">
            <span className="form-label">FPS</span>
            <select value={s.default_fps} onChange={e => update("default_fps", +e.target.value)}>
              {FPS_OPTIONS.map(f => <option key={f} value={f}>{f}</option>)}
            </select>
          </div>

          <div className="form-row">
            <span className="form-label">Quality</span>
            <select
              value={qualityIdx >= 0 ? qualityIdx : 2}
              onChange={e => update("default_quality_crf", QUALITY_PRESETS[+e.target.value].crf)}
            >
              {QUALITY_PRESETS.map((p, i) => <option key={p.label} value={i}>{p.label}</option>)}
            </select>
          </div>

          <div className="form-row">
            <span className="form-label">Encoder</span>
            <select value={s.hw_encoder} onChange={e => update("hw_encoder", e.target.value)}>
              <option value="auto">Auto-detect</option>
              <option value="h264_nvenc">NVENC (NVIDIA)</option>
              <option value="h264_videotoolbox">VideoToolbox (macOS)</option>
              <option value="h264_vaapi">VAAPI (Linux)</option>
              <option value="libx264">Software (libx264)</option>
            </select>
          </div>
          {hwEncoder && <p className="form-hint">Detected encoder: {hwEncoder}</p>}

          <div className="checkbox-row">
            <input type="checkbox" id="cursor" checked={s.capture_cursor} onChange={e => update("capture_cursor", e.target.checked)} />
            <label htmlFor="cursor">Capture mouse cursor</label>
          </div>

          <div className="checkbox-row">
            <input type="checkbox" id="tray" checked={s.minimize_to_tray} onChange={e => update("minimize_to_tray", e.target.checked)} />
            <label htmlFor="tray">Minimize to tray when recording</label>
          </div>
        </div>
      </div>

      {/* Replay Buffer */}
      <div className="settings-section">
        <h3>Replay Buffer</h3>
        <div className="card">
          <div className="form-row">
            <span className="form-label" title="Keep a rolling buffer of recent footage; Save clip keeps the last N minutes.">
              Length
            </span>
            <select
              aria-label="Replay buffer length"
              value={replayTargetSecs(s.replay_buffer_duration_secs)}
              onChange={e => update("replay_buffer_duration_secs", +e.target.value)}
            >
              {REPLAY_OPTIONS.map(o => <option key={o.secs} value={o.secs}>{o.label}</option>)}
            </select>
          </div>

          <div className="form-row">
            <span className="form-label" title="Where replay clips are saved. Leave empty to use the same folder as recordings.">
              Save folder
            </span>
            <input
              type="text"
              value={s.replay_output_dir}
              placeholder={`Same as recordings (${s.output_dir || "~/Videos/ClipLite"})`}
              onChange={e => update("replay_output_dir", e.target.value)}
              style={{ flex: 1 }}
            />
            <button className="btn btn-secondary btn-sm" style={{ marginLeft: 6 }} onClick={browseReplayDir}>Browse</button>
          </div>

          <div className="form-row">
            <span className="form-label" title="Filename template for replay clips. Tokens: {datetime} {date} {time}">
              Filename
            </span>
            <input
              type="text"
              value={s.replay_filename_template}
              onChange={e => update("replay_filename_template", e.target.value)}
              placeholder="replay_{datetime}"
            />
          </div>

          <p style={{ fontSize: 10, color: "var(--text-muted)", marginTop: 4 }}>
            Tokens: <code>{"{datetime}"}</code> → 20240101_143022 &nbsp;
            <code>{"{date}"}</code> → 20240101 &nbsp;
            <code>{"{time}"}</code> → 143022
          </p>

           <p style={{ fontSize: 10, color: "var(--text-muted)", marginTop: 2 }}>
             Current save path: <strong>
               {(s.replay_output_dir || s.output_dir || "~/Videos/ClipLite")}
               /{(s.replay_filename_template || "replay_{datetime}")}.mp4
             </strong>
           </p>

           <div className="form-row" style={{ marginTop: 12 }}>
             <span className="form-label" title="Maximum size for temporary buffer files. Oldest files are automatically cleaned up when exceeded. 0 uses the default (512 MB); the buffer is always bounded.">
               Max buffer size
             </span>
             <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
               <input
                 type="number"
                 min="0"
                 max="10000"
                 step="50"
                 value={s.max_replay_buffer_size_mb}
                 onChange={e => update("max_replay_buffer_size_mb", Math.max(0, +e.target.value))}
                 style={{ width: 80 }}
               />
               <span style={{ fontSize: 12, color: "var(--text-muted)" }}>MB (0 = default, 512 MB)</span>
             </div>
           </div>

           <div className="form-row">
             <span className="form-label" title="What happens to the buffered footage once a clip is saved.">
               After saving a clip
             </span>
             <select
               aria-label="After saving a clip"
               value={s.replay_clear_after_save ? "clear" : "keep"}
               onChange={e => update("replay_clear_after_save", e.target.value === "clear")}
             >
               <option value="clear">Start fresh (clear the buffer)</option>
               <option value="keep">Keep rolling (next clip may overlap)</option>
             </select>
           </div>
         </div>
       </div>

      {/* Hotkeys */}
      <div className="settings-section">
        <h3>Hotkeys</h3>
        <div className="card">
          <HotkeyRecorder hotkeys={s.hotkeys} onChange={updateHotkey} refreshKey={appliedTick} />
        </div>
      </div>

      <button className="btn btn-primary" style={{ width: "100%" }} disabled={!ready}
        onClick={async () => {
          const draft = s;
          try { await onSave(draft); setBaseline(draft); } catch { /* reported by the caller; keep the edits */ }
          setAppliedTick(t => t + 1);
        }}>
        Save Settings
      </button>
    </div>
  );
}
