import { useEffect, useState } from "react";
import { FPS_OPTIONS, QUALITY_PRESETS, type MonitorInfo, type Settings } from "../../types";
import { getMonitors } from "../../api";
import type { SectionProps } from "./types";

export const FIELDS: (keyof Settings)[] = [
  "selected_monitor", "default_fps", "default_quality_crf", "hw_encoder", "capture_cursor", "minimize_to_tray",
];

interface Props extends SectionProps {
  /** Encoder detected at startup ("auto" resolves to this). */
  hwEncoder?: string;
  /** The monitor can't change mid-recording. */
  recording: boolean;
}

export function CaptureSection({ s, update, hwEncoder, recording }: Props) {
  const [monitors, setMonitors] = useState<MonitorInfo[]>([]);
  useEffect(() => { getMonitors().then(setMonitors).catch(() => {}); }, []);
  const qualityIdx = QUALITY_PRESETS.findIndex(p => p.crf === s.default_quality_crf);

  return (
    <section className="settings-section" aria-labelledby="set-capture">
      <h3 id="set-capture">Capture</h3>
      <div className="card">
        <div className="form-row">
          <label className="form-label" htmlFor="set-monitor">Monitor</label>
          <select id="set-monitor" value={s.selected_monitor ?? 0} disabled={recording}
            onChange={e => update("selected_monitor", +e.target.value)}>
            {monitors.length > 0
              ? monitors.map((m, i) => <option key={i} value={i}>{m.name || `Display ${i + 1}`} ({m.width}×{m.height})</option>)
              : <option value={0}>Display 1 (1920×1080)</option>}
          </select>
        </div>
        {recording && <p className="form-hint">The monitor can't change while recording.</p>}

        <div className="form-row">
          <label className="form-label" htmlFor="set-fps">Frame rate</label>
          <select id="set-fps" value={s.default_fps} onChange={e => update("default_fps", +e.target.value)}>
            {FPS_OPTIONS.map(f => <option key={f} value={f}>{f} fps</option>)}
          </select>
        </div>

        <div className="form-row">
          <label className="form-label" htmlFor="set-quality">Quality</label>
          <select id="set-quality" value={qualityIdx >= 0 ? qualityIdx : 2}
            onChange={e => update("default_quality_crf", QUALITY_PRESETS[+e.target.value].crf)}>
            {QUALITY_PRESETS.map((p, i) => <option key={p.label} value={i}>{p.label}</option>)}
          </select>
        </div>

        <div className="form-row">
          <label className="form-label" htmlFor="set-encoder">Encoder</label>
          <select id="set-encoder" value={s.hw_encoder} onChange={e => update("hw_encoder", e.target.value)}>
            <option value="auto">Auto-detect</option>
            <option value="h264_nvenc">NVENC (NVIDIA)</option>
            <option value="h264_videotoolbox">VideoToolbox (macOS)</option>
            <option value="h264_vaapi">VAAPI (Linux)</option>
            <option value="libx264">Software (libx264)</option>
          </select>
        </div>
        {hwEncoder && <p className="form-hint">Detected encoder: {hwEncoder}</p>}

        <label className="checkbox-row">
          <input type="checkbox" checked={s.capture_cursor} onChange={e => update("capture_cursor", e.target.checked)} />
          Capture mouse cursor
        </label>
        <label className="checkbox-row">
          <input type="checkbox" checked={s.minimize_to_tray} onChange={e => update("minimize_to_tray", e.target.checked)} />
          Minimize to tray when recording
        </label>
      </div>
    </section>
  );
}
