import { useEffect, useState, useCallback, useRef } from "react";
import { listen } from "@tauri-apps/api/event";
import * as Dialog from "@radix-ui/react-dialog";
import * as Tooltip from "@radix-ui/react-tooltip";
import { LibraryView } from "./components/LibraryView";
import { SettingsView } from "./components/SettingsView";
import { TopBar } from "./components/TopBar";
import { AudioSettings, useAudioDevices } from "./components/AudioSettings";
import { ToastProvider, statusToToast, useToast } from "./components/Toasts";
import { useCapture } from "./capture";

import { getSettings, saveSettings, applyHotkeys, detectHwEncoder, applyCaptureSettings } from "./api";
import type { Settings, View } from "./types";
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
};

/** Settings that change what the capture engine records. */
const CAPTURE_KEYS: (keyof Settings)[] = [
  "selected_monitor", "default_fps", "default_quality_crf", "mic_device_id", "sys_audio_device_id",
];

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

  useEffect(() => {
    getSettings().then(s => { setSettings(s); setSettingsLoaded(true); }).catch(console.error);
    detectHwEncoder().then(setHwEncoder).catch(() => {});

    // Tray, hotkey, and replay events
    const unlisteners = [
      // The recorder page is gone; capture controls live in the top bar.
      listen("tray-start-recording", () => setView("library")),
      listen<string>("navigate", (e) => {
        if (e.payload === "settings") setView("settings");
        else if (e.payload === "library") setView("library");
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
  }, [toast]);

  // Persist a partial settings change immediately. Saves (and the engine
  // re-apply that must follow a capture-setting save) run in order.
  const settingsRef = useRef(settings);
  settingsRef.current = settings;
  const saveChain = useRef<Promise<unknown>>(Promise.resolve());
  const handleSettingsChange = useCallback(async (partial: Partial<Settings>) => {
    const next = { ...settingsRef.current, ...partial };
    settingsRef.current = next;
    setSettings(next);
    const capture = CAPTURE_KEYS.some(k => k in partial);
    saveChain.current = saveChain.current.then(async () => {
      try {
        await saveSettings(next);
        if (capture) await applyCaptureSettings();
      } catch (e) {
        console.error(e);
        if (capture) toast({ title: "Could not apply capture settings", detail: String(e), kind: "error" });
      }
    });
  }, [toast]);

  const handleSaveSettings = useCallback(async (draft: Settings) => {
    const old = settingsRef.current;
    // The audio card owns the devices and saves them immediately; the form
    // must not write back the copy it took when it opened.
    const s: Settings = {
      ...draft,
      mic_device: old.mic_device, mic_device_id: old.mic_device_id, sys_audio_device_id: old.sys_audio_device_id,
    };
    settingsRef.current = s;
    await saveSettings(s);
    setSettings(s);
    if (CAPTURE_KEYS.some(k => old[k] !== s[k])) {
      await applyCaptureSettings().catch(e =>
        toast({ title: "Could not apply capture settings", detail: String(e), kind: "error" }));
    }
    // Restart the hotkey listener only when the bindings changed (a restart
    // drops held-key state and briefly removes the hooks), and only here, not
    // on every incremental save.
    if (hotkeysChanged(old.hotkeys, s.hotkeys)) {
      await applyHotkeys().catch(console.error);
    }
    toast({ title: "Settings saved", kind: "success" });
  }, [toast]);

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
  const onStatus = useCallback((msg: string) => toast(statusToToast(msg)), [toast]);

  return (
    <div className="shell">
      <TopBar capture={capture} hotkeys={settings.hotkeys} onOpenSettings={() => setView("settings")} />

      <main className="main">
        <LibraryView onStatus={onStatus} />
      </main>

      <Dialog.Root open={view === "settings"} onOpenChange={o => setView(o ? "settings" : "library")}>
        <Dialog.Portal>
          <Dialog.Overlay className="sheet-overlay" />
          <Dialog.Content className="sheet" aria-describedby={undefined}>
            <div className="sheet-head">
              <Dialog.Title className="sheet-title">Settings</Dialog.Title>
              <Dialog.Close className="icon-btn" aria-label="Close settings">×</Dialog.Close>
            </div>
            <div className="sheet-body">
              <AudioSettings audio={audio} disabled={capture.recording} />
              <SettingsView
                settings={settings}
                onSave={handleSaveSettings}
                ready={settingsLoaded}
                hwEncoder={hwEncoder}
                recording={capture.recording}
              />
            </div>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
    </div>
  );
}
