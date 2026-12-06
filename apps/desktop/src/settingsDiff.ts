import type { Settings } from "./types";

/** Settings that change what the capture engine records or buffers. A save
 *  that changes any of them must be followed by `apply_capture_settings`.
 *  Folders, filename templates, tray, hotkeys and the replay "after saving"
 *  behaviour are read at use time, so they don't count. */
export const CAPTURE_KEYS = [
  "selected_monitor", "default_fps", "default_quality_crf", "hw_encoder", "capture_cursor",
  "mic_device", "mic_device_id", "sys_audio_device", "sys_audio_device_id",
  "replay_buffer_duration_secs", "max_replay_buffer_size_mb",
] as const satisfies readonly (keyof Settings)[];

export function captureChanged(old: Settings, next: Settings): boolean {
  // Device fields are saved as undefined when cleared; null and undefined both mean "none".
  return CAPTURE_KEYS.some(k => (old[k] ?? null) !== (next[k] ?? null));
}
