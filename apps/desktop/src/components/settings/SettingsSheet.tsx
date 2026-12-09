import { useCallback, useEffect, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import type { Settings } from "../../types";
import type { AudioDevices } from "../AudioSettings";
import { CaptureSection } from "./CaptureSection";
import { AudioSection } from "./AudioSection";
import { ReplaySection } from "./ReplaySection";
import { HotkeysSection } from "./HotkeysSection";
import { OverlaySection } from "./OverlaySection";
import { StorageSection } from "./StorageSection";
import { DiagnosticsSection } from "./DiagnosticsSection";

interface Props {
  open: boolean;
  /** Close was requested (X, Esc, overlay); the owner may ask about unsaved edits first. */
  onRequestClose: () => void;
  settings: Settings;
  onSave: (s: Settings) => void | Promise<void>;
  /** False until the real settings arrived (never save the placeholder). */
  ready: boolean;
  hwEncoder?: string;
  recording: boolean;
  audio: AudioDevices;
  /** Reports whether the form holds edits that weren't saved. */
  onDirtyChange: (dirty: boolean) => void;
  /** Diagnostics consent changed (applied at once, outside the draft). */
  onConsentChange: (consent: boolean | null) => void;
}

/** Right-hand settings panel. Edits stay in a draft while the sheet is open;
 *  audio devices are the exception and save immediately. */
export function SettingsSheet({ open, onRequestClose, ...panel }: Props) {
  return (
    <Dialog.Root open={open} onOpenChange={o => { if (!o) onRequestClose(); }}>
      <Dialog.Portal>
        <Dialog.Overlay className="sheet-overlay" />
        <Dialog.Content className="sheet" aria-describedby={undefined}>
          <div className="sheet-head">
            <Dialog.Title className="sheet-title">Settings</Dialog.Title>
            <Dialog.Close className="icon-btn" aria-label="Close settings">×</Dialog.Close>
          </div>
          <SettingsPanel key={panel.ready ? "ready" : "loading"} {...panel} />
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function SettingsPanel({ settings, onSave, ready, hwEncoder, recording, audio, onDirtyChange, onConsentChange }: Omit<Props, "open" | "onRequestClose">) {
  const [draft, setDraft] = useState<Settings>({ ...settings });
  // What the form last matched on disk: its opening copy, then each saved draft.
  const [baseline, setBaseline] = useState<Settings>(draft);
  const [saving, setSaving] = useState(false);
  const [appliedTick, setAppliedTick] = useState(0);
  const dirty = JSON.stringify(draft) !== JSON.stringify(baseline);
  useEffect(() => { onDirtyChange(dirty); }, [dirty, onDirtyChange]);
  useEffect(() => () => onDirtyChange(false), [onDirtyChange]);

  const update = useCallback(<K extends keyof Settings>(key: K, value: Settings[K]) =>
    setDraft(prev => ({ ...prev, [key]: value })), []);
  const updateHotkey = useCallback((action: string, value: string) =>
    setDraft(prev => ({ ...prev, hotkeys: { ...prev.hotkeys, [action]: value } })), []);

  const save = async () => {
    const saved = draft;
    setSaving(true);
    try { await onSave(saved); setBaseline(saved); } catch { /* reported by the caller; keep the edits */ }
    setSaving(false);
    setAppliedTick(t => t + 1);
  };

  return (
    <>
      <div className="sheet-body">
        <CaptureSection s={draft} update={update} hwEncoder={hwEncoder} recording={recording} />
        <AudioSection audio={audio} recording={recording} />
        <ReplaySection s={draft} update={update} />
        <HotkeysSection hotkeys={draft.hotkeys} onChange={updateHotkey} refreshKey={appliedTick} />
        <OverlaySection s={draft} update={update} />
        <StorageSection s={draft} update={update} />
        <DiagnosticsSection onConsentChange={onConsentChange} />
      </div>
      <div className="sheet-foot">
        <span className="sheet-foot-note" aria-live="polite">{dirty ? "Unsaved changes" : ""}</span>
        <button type="button" className="btn" disabled={!dirty || saving} onClick={() => setDraft(baseline)}>Revert</button>
        <button type="button" className="btn btn-primary" disabled={!ready || !dirty || saving} onClick={save}>
          {saving ? "Saving…" : "Save"}
        </button>
      </div>
    </>
  );
}
