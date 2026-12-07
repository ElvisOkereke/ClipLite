import { useCallback, useRef, useState } from "react";
import { listAudioDevices, listSystemAudioDevices } from "../api";
import type { AudioConfig, AudioDevice, Settings } from "../types";
import { autoSelectPlan, isGpuAudioDevice } from "../audioSelect";

export interface AudioSelection { micId: string | null; micName: string | null; sysId: string | null }

export interface AudioDevices {
  mics: AudioDevice[];
  sys: AudioDevice[];
  selection: AudioSelection;
  /** What the engine is started with (session-only fallbacks included). */
  config: AudioConfig;
  /** Re-list devices and auto-select (persisting only devices Settings has no value for). */
  rescan(): void;
  setMic(id: string | null): void;
  setSys(id: string | null): void;
}

/** Device lists plus the live selection. App owns it so capture and the
 *  settings card share one selection; App runs `rescan()` once at startup. */
export function useAudioDevices(
  settings: Settings,
  persist: (partial: Partial<Settings>) => void,
): AudioDevices {
  const [mics, setMics] = useState<AudioDevice[]>([]);
  const [sys, setSys] = useState<AudioDevice[]>([]);
  // null until the first scan: until then the saved settings are the selection.
  const [scanned, setScanned] = useState<AudioSelection | null>(null);
  const settingsRef = useRef(settings);
  settingsRef.current = settings;

  const rescan = useCallback(() => {
    Promise.all([
      listAudioDevices().catch(() => [] as AudioDevice[]),
      listSystemAudioDevices().catch(() => [] as AudioDevice[]),
    ]).then(([m, s]) => {
      setMics(m);
      setSys(s);
      const saved = settingsRef.current;
      const plan = autoSelectPlan({ micId: saved.mic_device_id, sysId: saved.sys_audio_device_id }, { mics: m, sys: s });
      setScanned(prev => {
        // Start from the saved values (the old recorder page did the same on load).
        const base = prev ?? { micId: saved.mic_device_id ?? null, micName: null, sysId: saved.sys_audio_device_id ?? null };
        return {
          micId: plan.selection.micId ?? base.micId,
          micName: plan.selection.micId ? plan.selection.micName : base.micName,
          sysId: plan.selection.sysId ?? base.sysId,
        };
      });
      // One persist (and one engine re-apply) for everything auto-selected.
      if (plan.persist) persist(plan.persist);
    });
  }, [persist]);

  const setMic = useCallback((id: string | null) => {
    const dev = mics.find(d => d.id === id);
    setScanned(prev => ({ sysId: settingsRef.current.sys_audio_device_id ?? null, ...prev, micId: id, micName: dev?.name ?? null }));
    persist({ mic_device_id: id ?? undefined, mic_device: dev?.name ?? undefined });
  }, [mics, persist]);

  const setSysId = useCallback((id: string | null) => {
    setScanned(prev => ({
      micId: settingsRef.current.mic_device_id ?? null, micName: settingsRef.current.mic_device ?? null, ...prev, sysId: id,
    }));
    persist({ sys_audio_device_id: id ?? undefined });
  }, [persist]);

  const selection: AudioSelection = scanned ?? {
    micId: settings.mic_device_id ?? null, micName: settings.mic_device ?? null, sysId: settings.sys_audio_device_id ?? null,
  };

  return {
    mics, sys, selection, rescan, setMic, setSys: setSysId,
    config: { mic_device: selection.micName, mic_device_id: selection.micId, sys_device_id: selection.sysId },
  };
}

/** Microphone and system-audio selection (moved from the old recorder page). */
export function AudioSettings({ audio, disabled }: { audio: AudioDevices; disabled: boolean }) {
  const { mics, sys, selection } = audio;
  const isGpuSelected = selection.sysId
    ? isGpuAudioDevice(sys.find(d => d.id === selection.sysId)?.name ?? "")
    : false;

  return (
    <div className="card">
      <div className="card-title card-title-row" style={{ justifyContent: "flex-end" }}>
        <button className="btn btn-sm" title="Re-scan audio devices" aria-label="Re-scan audio devices"
          onClick={audio.rescan} disabled={disabled}>↻</button>
      </div>

      <div className="form-row">
        <label className="form-label" htmlFor="audio-mic">Microphone</label>
        <select id="audio-mic" value={selection.micId ?? ""} disabled={disabled}
          onChange={e => audio.setMic(e.target.value || null)}>
          <option value="">None</option>
          {mics.map(d => <option key={d.id} value={d.id}>{d.name}</option>)}
        </select>
      </div>

      <div className="form-row">
        <label className="form-label" htmlFor="audio-sys"
          title="Captures speaker output. Avoid NVIDIA/GPU audio — causes dropped frames.">System audio</label>
        <select id="audio-sys" value={selection.sysId ?? ""} disabled={disabled}
          className={isGpuSelected ? "warn" : undefined}
          onChange={e => audio.setSys(e.target.value || null)}>
          <option value="">None</option>
          {sys.map(d => (
            <option key={d.id} value={d.id}>
              {d.name}{d.kind === "loopback" ? " [Loopback]" : ""}{isGpuAudioDevice(d.name) ? " ⚠ GPU" : ""}
            </option>
          ))}
        </select>
      </div>
      {isGpuSelected && (
        <p className="form-warn">GPU audio shares hardware with the capture engine and may cause dropped frames.</p>
      )}
      {disabled && <p className="form-hint">Audio devices can't change while recording.</p>}
    </div>
  );
}
