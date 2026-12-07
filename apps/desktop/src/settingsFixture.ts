import type { Settings } from "./types";

/** A complete Settings object for tests. */
export const SAMPLE: Settings = {
  output_dir: "C:/Clips",
  default_format: "mp4",
  default_fps: 30,
  default_quality_crf: 28,
  mic_device: null,
  mic_device_id: null,
  sys_audio_device: null,
  sys_audio_device_id: null,
  capture_cursor: true,
  show_keystroke_hud: true,
  hotkeys: { start: "Ctrl+Shift+R" },
  hw_encoder: "auto",
  minimize_to_tray: true,
  filename_template: "recording_{datetime}",
  replay_buffer_duration_secs: 120,
  replay_output_dir: "",
  replay_filename_template: "replay_{datetime}",
  selected_monitor: 0,
  max_replay_buffer_size_mb: 500,
  replay_clear_after_save: true,
  overlay_enabled: true,
  overlay_corner: "top-right",
  overlay_rec_timer: true,
  overlay_sound: false,
};
