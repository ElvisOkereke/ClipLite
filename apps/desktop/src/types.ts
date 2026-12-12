export interface Region {
  x: number;
  y: number;
  width: number;
  height: number;
  monitor: number;
}

export interface AudioConfig {
  mic_device:    string | null;  // legacy dshow name
  sys_device_id: string | null;  // WASAPI endpoint ID for speaker loopback
  mic_device_id: string | null;  // WASAPI endpoint ID for mic (no dshow)
}

export interface EncConfig {
  fps: number;
  quality_crf: number;
  format: string;
  hw_encoder: string;
}

export interface AudioDevice {
  id: string;
  name: string;
  kind: "input" | "output" | "loopback";
}

export interface MonitorInfo {
  index: number;
  name: string;
  x: number;
  y: number;
  width: number;
  height: number;
  is_primary: boolean;
  refresh_rate: number;
}

export interface Clip {
  id: number;
  filename: string;
  filepath: string;
  duration_s: number;
  width: number;
  height: number;
  fps: number;
  filesize_b: number;
  format: string;
  created_at: string;
  tags: string;
  thumbnail: string;
  kind: ClipKind;
  app: string | null;     // source app display name; null = "Desktop"
  title: string | null;   // user-typed title (set by rename)
  favorite: boolean;
  missing: boolean;       // file not found when the list was loaded
}

export type ClipKind = "replay" | "recording" | "export";

/** How a clip is removed: keep the file, or send it to the Recycle Bin. */
export type RemoveMode = "library" | "recycle";

/** Disk use of one folder that holds clips (storage_summary). */
export interface FolderUsage {
  folder: string;
  clips_bytes: number;
  clip_count: number;
  free_bytes: number | null;
}

export interface RecordingStatus {
  is_recording: boolean;
  is_paused: boolean;
  elapsed_seconds: number;
  output_path: string | null;
  replay_active: boolean;
  buffered_secs: number;
  restarts: number;
}

export interface Settings {
  output_dir: string;
  default_format: string;
  default_fps: number;
  default_quality_crf: number;
  mic_device: string | null;
  mic_device_id: string | null;        // WASAPI endpoint ID for mic
  sys_audio_device: string | null;
  sys_audio_device_id: string | null;  // WASAPI endpoint ID for speaker loopback
  capture_cursor: boolean;
  show_keystroke_hud: boolean;
  hotkeys: Record<string, string>;
  hw_encoder: string;
  minimize_to_tray: boolean;
  filename_template: string;
  replay_buffer_duration_secs: number;  // 0 = disabled
  replay_output_dir: string;            // empty = same as output_dir
  replay_filename_template: string;     // e.g. "replay_{datetime}"
  selected_monitor: number;             // last-used monitor index (0 = primary)
  max_replay_buffer_size_mb: number;    // max temp buffer size in MB (0 = default, 512 MB; always bounded)
  replay_clear_after_save: boolean;     // true = a saved clip is dropped from the buffer (next clip starts fresh)
  overlay_enabled: boolean;             // in-game pop-ups
  overlay_corner: OverlayCorner;        // corner of the captured monitor
  overlay_rec_timer: boolean;           // REC timer chip while recording
  overlay_sound: boolean;               // tone on save/start/stop (off: it would be recorded)
  /** Automatic diagnostics: null = never asked, true = on, false = Not now / off.
   *  Changed only by the diagnostics commands (save_settings keeps Rust's value). */
  diagnostics_consent: boolean | null;
  /** Diagnostics server; present only when changed from the build default (Rust-owned). */
  diagnostics_endpoint?: string;
  /** UI-only, never stored: false when a stored yes was given under an older
   *  privacy-policy version (from diagnostics_status.consent_version_ok). */
  consent_version_ok?: boolean;
}

/** Settings → Diagnostics state (diagnostics_status). */
export interface DiagnosticsStatus {
  consent: boolean | null;
  /** False when a stored yes was given under an older policy version (ask again). */
  consent_version_ok: boolean;
  /** False when this build has no diagnostics server (nothing is built or sent). */
  upload_available: boolean;
  /** Unix seconds of the last report sent. */
  last_sent: number | null;
  pending: number;
}

/** delete_my_data result. */
export type DeleteOutcome = "deleted" | "queued" | "nothing_to_delete";

export type OverlayCorner = "top-left" | "top-right" | "bottom-left" | "bottom-right";

/** Overlay pop-up payload (`overlay-notice`), tagged by `kind`. */
export type OverlayNotice =
  | { kind: "clipSaved"; id: string; secs: number | null; app: string | null; shortcut: string | null; thumbnail: string | null }
  | { kind: "thumbnailReady"; id: string; thumbnail: string }
  | { kind: "recordingStarted"; app: string | null }
  | { kind: "recordingPaused" }
  | { kind: "recordingResumed" }
  | { kind: "recordingStopped"; filename: string }
  | { kind: "bufferOn"; secs: number }
  | { kind: "bufferOff" }
  | { kind: "captureRestarted" }
  | { kind: "error"; message: string };

/** Overlay event payloads carry an increasing `seq` (acked by `hide_overlay`). */
export type Stamped<T> = T & { seq: number };

/** REC chip state (`overlay-rec`). */
export interface RecState {
  recording: boolean;
  paused: boolean;
  startedAtMs: number | null;
  pausedTotalMs: number;
}

export type View = "library" | "settings";

export const QUALITY_PRESETS = [
  { label: "Low",       crf: 35 },
  { label: "Medium",    crf: 30 },
  { label: "High",      crf: 28 },
  { label: "Very High", crf: 23 },
  { label: "Lossless",  crf: 18 },
] as const;

export const FPS_OPTIONS = [15, 24, 30, 60] as const;

/** Trim-dialog export formats (recording itself is always MP4). */
export const EXPORT_FORMATS = [
  { value: "mp4",  label: "MP4 · lossless", ext: "mp4" },
  { value: "webm", label: "WebM",           ext: "webm" },
  { value: "gif",  label: "GIF",            ext: "gif" },
] as const;
export type ExportFormat = typeof EXPORT_FORMATS[number]["value"];
