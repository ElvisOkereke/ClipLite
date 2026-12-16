import { useEffect, useState, useCallback, useRef } from "react";
import { listen } from "@tauri-apps/api/event";
import * as Dialog from "@radix-ui/react-dialog";
import * as Tooltip from "@radix-ui/react-tooltip";
import { LibraryView } from "./components/LibraryView";
import { SettingsSheet } from "./components/settings/SettingsSheet";
import { TopBar } from "./components/TopBar";
import { useAudioDevices } from "./components/AudioSettings";
import { ToastProvider, useToast } from "./components/Toasts";
import { ConsentModal } from "./components/ConsentModal";
import { consentNeeded } from "./diagnostics";
import { useCapture } from "./capture";

import { getSettings, saveSettings, applyHotkeys, detectHwEncoder, applyCaptureSettings, setDiagnosticsConsent, diagnosticsStatus } from "./api";
import type { Settings, View } from "./types";
import { captureChanged, CAPTURE_KEYS } from "./settingsDiff";
import { firedMessage, elevatedNoticeText, hotkeysChanged, type HotkeyFiredEvent } from "./hotkeys";

const DEFAULT_SETTINGS: Settings = {
  output_dir: "",
  default_format: "mp4",
  default_fps: 30,
  default_quality_crf: 28,
  mic_device: null,
  mic_device_id: null,
  sys_audio_device: null,
  sys_audio_device_id: null,
  capture_cursor: true,
  show_keystroke_hud: true,
  hotkeys: {}, // loaded from Rust (Settings::default is the single source)
  hw_encoder: "auto",
  minimize_to_tray: true,
  filename_template: "recording_{datetime}",
  replay_buffer_duration_secs: 0,
  replay_output_dir: "",
  replay_filename_template: "replay_{datetime}",
  selected_monitor: 0,
  max_replay_buffer_size_mb: 500,
  replay_clear_after_save: true,
  overlay_enabled: true,
  overlay_corner: "top-right",
  overlay_rec_timer: true,
  overlay_sound: false,
  diagnostics_consent: null,
};

export default function App() {
  return (
    <ToastProvider>
      <Tooltip.Provider delayDuration={400}>
        <Shell />
      </Tooltip.Provider>
    </ToastProvider>
  );
}

function Shell() {
  const { toast } = useToast();
  const [view,           setView]           = useState<View>("library");
  const [settings,       setSettings]       = useState<Settings>(DEFAULT_SETTINGS);
  const [hwEncoder,      setHwEncoder]      = useState("h264_nvenc");
  const [settingsLoaded, setSettingsLoaded] = useState(false);
  // Can this build send diagnostics? null until known; never asks for consent otherwise.
  const [uploadAvailable, setUploadAvailable] = useState<boolean | null>(null);
  // False when the stored yes predates the current privacy policy (ask again).
  const [consentVersionOk, setConsentVersionOk] = useState(true);
  useEffect(() => {
    diagnosticsStatus().then(s => {
      setUploadAvailable(s.upload_available);
      setConsentVersionOk(s.consent_version_ok);
    }).catch(e => {
      console.error(e);
      setUploadAvailable(false);
    });
  }, []);
  // Unsaved edits in the settings form; closing the sheet asks before dropping them.
  const dirtyRef = useRef(false);
  const [confirmDiscard, setConfirmDiscard] = useState(false);
  const setDirty = useCallback((d: boolean) => { dirtyRef.current = d; }, []);
  const goTo = useCallback((v: View) => {
    if (v === "library" && dirtyRef.current) setConfirmDiscard(true);
    else setView(v);
  }, []);

  useEffect(() => {
    getSettings().then(s => { setSettings(s); setSettingsLoaded(true); }).catch(console.error);
    detectHwEncoder().then(setHwEncoder).catch(() => {});

    // Tray, hotkey, and replay events
    const unlisteners = [
      // Tray "Start Recording" runs in Rust (same path as the Start hotkey).
      listen<string>("navigate", (e) => {
        if (e.payload === "settings" || e.payload === "library") goTo(e.payload);
      }),
      listen<HotkeyFiredEvent>("hotkey-fired", (e) => {
        // Replay saves already get the "replay-saved" toast; show only failures then.
        if (e.payload.action === "replay_save" && !e.payload.error) return;
        const m = firedMessage(e.payload);
        toast({ title: m.text, kind: m.error ? "error" : "info" });
      }),
      listen<{ exe: string }>("elevated-foreground", (e) => toast({
        title: "Shortcuts may be blocked",
        detail: elevatedNoticeText(e.payload.exe ?? ""),
        kind: "info",
        duration: Infinity, // stays until dismissed, like the old banner
      })),
      listen<string>("replay-saved", (e) => {
        const filename = e.payload.split(/[/\\]/).pop() ?? e.payload;
        toast({ title: "Clip saved", detail: filename, kind: "success" });
      }),
    ];

    return () => { unlisteners.forEach(u => u.then(f => f())); };
  }, [toast, goTo]);

  // Persist a partial settings change immediately. Saves (and the engine
  // re-apply that must follow a capture-setting save) run in order.
  const settingsRef = useRef(settings);
  settingsRef.current = settings;
  const saveChain = useRef<Promise<unknown>>(Promise.resolve());
  const handleSettingsChange = useCallback(async (partial: Partial<Settings>) => {
    const next = { ...settingsRef.current, ...partial };
    // Optimistic: the UI (and a queued full save) sees the change right away.
    settingsRef.current = next;
    setSettings(next);
    const capture = CAPTURE_KEYS.some(k => k in partial);
    saveChain.current = saveChain.current.then(async () => {
      try {
        // Latest state at run time, so a queued full save isn't overwritten.
        await saveSettings(settingsRef.current);
        if (capture) await applyCaptureSettings();
      } catch (e) {
        console.error(e);
        if (capture) toast({ title: "Could not apply capture settings", detail: String(e), kind: "error" });
      }
    });
  }, [toast]);

  // Runs in the same chain as the incremental saves, so saves stay in order.
  // Resolves either way (a failure is toasted); the form stays as typed.
  const handleSaveSettings = useCallback((draft: Settings): Promise<void> => {
    const run = saveChain.current.then(async () => {
      const old = settingsRef.current;
      // The audio card owns the devices and saves them immediately; the form
      // must not write back the copy it took when it opened.
      const s: Settings = {
        ...draft,
        mic_device: old.mic_device, mic_device_id: old.mic_device_id, sys_audio_device_id: old.sys_audio_device_id,
        // Diagnostics consent is owned by its own commands (Rust keeps it too).
        diagnostics_consent: old.diagnostics_consent,
      };
      await saveSettings(s);
      settingsRef.current = s;
      setSettings(s);
      // Restart the hotkey listener only when the bindings changed (a restart
      // drops held-key state and briefly removes the hooks), and only here, not
      // on every incremental save.
      if (hotkeysChanged(old.hotkeys, s.hotkeys)) {
        await applyHotkeys().catch(console.error);
      }
      if (captureChanged(old, s)) {
        await applyCaptureSettings().catch(e =>
          toast({ title: "Could not apply capture settings", detail: String(e), kind: "error" }));
      }
      toast({ title: "Settings saved", kind: "success" });
    });
    const done = run.catch(e => { toast({ title: "Could not save settings", detail: String(e), kind: "error" }); throw e; });
    saveChain.current = done.catch(() => {});
    return done;
  }, [toast]);

  // Diagnostics consent: changed in Rust by its commands; mirror it here.
  const handleConsentChange = useCallback((consent: boolean | null) => {
    const next = { ...settingsRef.current, diagnostics_consent: consent };
    settingsRef.current = next;
    setSettings(next);
  }, []);
  // The one-time question. Answered (or closed) once: it never comes back,
  // even if storing the answer fails.
  const answerConsent = useCallback((on: boolean) => {
    handleConsentChange(on);
    setConsentVersionOk(true);
    setDiagnosticsConsent(on).catch(e => {
      console.error(e);
      if (on) toast({ title: "Could not turn on diagnostics", detail: String(e), kind: "error" });
    });
  }, [handleConsentChange, toast]);

  const audio = useAudioDevices(settings, handleSettingsChange);
  // Startup: list devices and auto-select once the real settings arrived
  // (auto-selection persists to Settings, which the Rust engine reads).
  const autoSelected = useRef(false);
  useEffect(() => {
    if (!settingsLoaded || autoSelected.current) return;
    autoSelected.current = true;
    audio.rescan();
  }, [settingsLoaded, audio]);

  const capture = useCapture({ settings, hwEncoder, audio: audio.config });

  return (
    <div className="shell">
      <TopBar capture={capture} hotkeys={settings.hotkeys} onOpenSettings={() => goTo("settings")} />

      <main className="main">
        <LibraryView hotkeys={settings.hotkeys} bufferSecs={capture.bufferTargetSecs} />
      </main>

      <SettingsSheet
        open={view === "settings"}
        onRequestClose={() => goTo("library")}
        settings={settings}
        onSave={handleSaveSettings}
        ready={settingsLoaded}
        hwEncoder={hwEncoder}
        recording={capture.recording}
        audio={audio}
        onDirtyChange={setDirty}
        onConsentChange={handleConsentChange}
      />

      <ConsentModal open={consentNeeded({ ...settings, consent_version_ok: consentVersionOk }, settingsLoaded, uploadAvailable)} onAnswer={answerConsent} />

      <Dialog.Root open={confirmDiscard} onOpenChange={setConfirmDiscard}>
        <Dialog.Portal>
          <Dialog.Overlay className="sheet-overlay confirm-overlay" />
          <Dialog.Content className="confirm" role="alertdialog">
            <Dialog.Title className="confirm-title">Discard unsaved settings?</Dialog.Title>
            <Dialog.Description className="confirm-text">
              Your changes in Settings haven't been saved.
            </Dialog.Description>
            <div className="confirm-actions">
              <Dialog.Close className="btn">Keep editing</Dialog.Close>
              <button type="button" className="btn danger" onClick={() => {
                dirtyRef.current = false;
                setConfirmDiscard(false);
                setView("library");
              }}>Discard</button>
            </div>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
    </div>
  );
}
