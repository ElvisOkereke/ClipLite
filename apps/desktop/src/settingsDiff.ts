import type { Settings } from "./types";

/** Settings that need the capture engine restarted (`apply_capture_settings`).
 *  Not included: replay length and size cap (save_settings applies them live via
 *  SetLimits; a restart would throw away the buffered footage), capture_cursor
 *  (the engine always captures the cursor), and folders, templates, tray, hotkeys
 *  and "after saving", which are read when used. */
export const CAPTURE_KEYS = [
  "selected_monitor", "default_fps", "default_quality_crf", "hw_encoder",
  "mic_device", "mic_device_id", "sys_audio_device", "sys_audio_device_id",
] as const satisfies readonly (keyof Settings)[];

export function captureChanged(old: Settings, next: Settings): boolean {
  // Device fields are saved as undefined when cleared; null and undefined both mean "none".
  return CAPTURE_KEYS.some(k => (old[k] ?? null) !== (next[k] ?? null));
}
