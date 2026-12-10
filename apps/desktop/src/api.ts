/**
 * Tauri command wrappers — typed bridge to the Rust backend.
 */
import { invoke } from "@tauri-apps/api/core";
import type {
  AudioConfig, AudioDevice, Clip, DeleteOutcome, DiagnosticsStatus, EncConfig, ExportFormat, FolderUsage,
  MonitorInfo, RecordingStatus, Region, RemoveMode, Settings,
} from "./types";
import type { HotkeyDescription, HotkeyStatus } from "./hotkeys";

// FFmpeg
export const detectHwEncoder = () => invoke<string>("detect_hw_encoder");

// Recording
export const startRecording = (
  region: Region,
  audio_cfg: AudioConfig,
  enc_cfg: EncConfig,
) => invoke<string>("start_recording", { region, audioCfg: audio_cfg, encCfg: enc_cfg });

export const stopRecording = () => invoke<string>("stop_recording");
export const pauseRecording = () => invoke<void>("pause_recording");
export const resumeRecording = () => invoke<void>("resume_recording");
export const getRecordingStatus = () => invoke<RecordingStatus>("get_recording_status");

// Replay buffer
export const startReplay = (region: Region, audio_cfg: AudioConfig, enc_cfg: EncConfig) =>
  invoke<string>("start_replay", { region, audioCfg: audio_cfg, encCfg: enc_cfg });
export const stopReplay  = () => invoke<void>("stop_replay");
export const saveReplay  = (secs: number) => invoke<string>("save_replay", { secs });

// Audio
export const listAudioDevices = () => invoke<AudioDevice[]>("list_audio_devices");
export const listSystemAudioDevices = () => invoke<AudioDevice[]>("list_system_audio_devices");

// Library
export const getClips = (search = "") => invoke<Clip[]>("get_clips", { search });
export const removeClip = (clipId: number, mode: RemoveMode) =>
  invoke<void>("remove_clip", { clipId, mode });
/** Renames the file to the sanitized title (extension kept); returns the updated clip. */
export const renameClip = (clipId: number, title: string) =>
  invoke<Clip>("rename_clip", { clipId, title });
export const setFavorite = (clipId: number, favorite: boolean) =>
  invoke<void>("set_favorite", { clipId, favorite });
export const revealInExplorer = (path: string) => invoke<void>("reveal_in_explorer", { path });
/** Puts the files on the clipboard (CF_HDROP) so they paste as attachments. */
export const copyFilesToClipboard = (paths: string[]) =>
  invoke<void>("copy_files_to_clipboard", { paths });
export const storageSummary = () => invoke<FolderUsage[]>("storage_summary");
export const updateClipTags = (clip_id: number, tags: string) =>
  invoke<void>("update_clip_tags", { clipId: clip_id, tags });

// Settings
export const getSettings = () => invoke<Settings>("get_settings");
export const saveSettings = (settings: Settings) => invoke<void>("save_settings", { settings });
export const applyHotkeys = () => invoke<void>("apply_hotkeys");

// Utility
export const getMonitors = () => invoke<MonitorInfo[]>("get_monitors");
export const openPath = (path: string) => invoke<void>("open_path", { path });
/** Trims a library clip into `<stem> (trim).<ext>` next to it; returns the new library row. */
export const exportClip = (
  sourceClipId: number,
  startTime: number,
  endTime: number,
  format: ExportFormat,
) => invoke<Clip>("export_clip", { sourceClipId, startTime, endTime, format });

// Re-apply monitor/audio/fps/quality to the running replay buffer (no-op while recording)
export const applyCaptureSettings = () => invoke<void>("apply_capture_settings");

// Hotkeys (Rust owns capture, matching and actions)
export const beginHotkeyCapture = () => invoke<void>("begin_hotkey_capture");
export const cancelHotkeyCapture = () => invoke<void>("cancel_hotkey_capture");
export const describeHotkeys = (hotkeys: Record<string, string>) =>
  invoke<Record<string, HotkeyDescription>>("describe_hotkeys", { hotkeys });
export const defaultHotkeys = () => invoke<Record<string, string>>("default_hotkeys");
export const getHotkeyStatus = () =>
  invoke<{ hotkey_status: HotkeyStatus | null }>("get_debug_state").then(s => s.hotkey_status);
/** Canonical chord from WebView `KeyboardEvent.code`s (capture compatibility mode; logged in Rust). */
export const chordFromWeb = (codes: string[]) =>
  invoke<{ canonical: string; display: string }>("chord_from_web", { codes });

// Diagnostics (consent, manual reports, delete)
export const diagnosticsStatus = () => invoke<DiagnosticsStatus>("diagnostics_status");
export const setDiagnosticsConsent = (on: boolean) =>
  invoke<DiagnosticsStatus>("set_diagnostics_consent", { on });
/** Builds a report with the note and shows it in Explorer; nothing is sent until confirmSend. */
export const sendReportNow = (note: string | null) =>
  invoke<{ preview_path: string }>("send_report_now", { note });
export const confirmSend = (path: string) => invoke<void>("confirm_send", { path });
export const openReportsFolder = () => invoke<void>("open_reports_folder");
export const deleteMyData = () => invoke<DeleteOutcome>("delete_my_data");
