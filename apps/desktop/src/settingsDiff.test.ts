import { describe, it, expect } from "vitest";
import { captureChanged } from "./settingsDiff";
import { SAMPLE } from "./settingsFixture";


describe("captureChanged", () => {
  it("is false for each overlay field", () => {
    expect(captureChanged(SAMPLE, { ...SAMPLE, overlay_enabled: !SAMPLE.overlay_enabled })).toBe(false);
    expect(captureChanged(SAMPLE, { ...SAMPLE, overlay_corner: "bottom-left" })).toBe(false);
    expect(captureChanged(SAMPLE, { ...SAMPLE, overlay_rec_timer: !SAMPLE.overlay_rec_timer })).toBe(false);
    expect(captureChanged(SAMPLE, { ...SAMPLE, overlay_sound: !SAMPLE.overlay_sound })).toBe(false);
  });
  it("is false for an identical copy", () => {
    expect(captureChanged(SAMPLE, { ...SAMPLE })).toBe(false);
  });
  it("fps change counts", () => {
    expect(captureChanged(SAMPLE, { ...SAMPLE, default_fps: 60 })).toBe(true);
  });
  it("output folder change does not", () => {
    expect(captureChanged(SAMPLE, { ...SAMPLE, output_dir: "D:/Other" })).toBe(false);
  });
  it("mic id change counts", () => {
    expect(captureChanged(SAMPLE, { ...SAMPLE, mic_device_id: "mic-1" })).toBe(true);
  });
  it("replay_clear_after_save does not", () => {
    expect(captureChanged(SAMPLE, { ...SAMPLE, replay_clear_after_save: false })).toBe(false);
  });
  it("monitor, quality, mic name and device ids count", () => {
    for (const patch of [
      { selected_monitor: 1 }, { default_quality_crf: 23 },
      { mic_device: "Mic" }, { sys_audio_device_id: "s1" },
    ]) expect(captureChanged(SAMPLE, { ...SAMPLE, ...patch })).toBe(true);
  });
  it("hw_encoder and sys_audio_device name do not (encoder is startup-detected; the name is unused, the id matters)", () => {
    for (const patch of [{ hw_encoder: "libx264" }, { sys_audio_device: "Spk" }])
      expect(captureChanged(SAMPLE, { ...SAMPLE, ...patch })).toBe(false);
  });
  it("replay length and cap do not (save_settings applies them live; a restart would drop the buffer)", () => {
    for (const patch of [{ replay_buffer_duration_secs: 300 }, { max_replay_buffer_size_mb: 900 }, { capture_cursor: false }])
      expect(captureChanged(SAMPLE, { ...SAMPLE, ...patch })).toBe(false);
  });
  it("templates, tray and hotkeys do not", () => {
    expect(captureChanged(SAMPLE, {
      ...SAMPLE, filename_template: "x", replay_filename_template: "y", replay_output_dir: "E:/", minimize_to_tray: false,
      hotkeys: {},
    })).toBe(false);
  });
  it("treats null and undefined ids alike", () => {
    expect(captureChanged(SAMPLE, { ...SAMPLE, mic_device_id: undefined as unknown as null })).toBe(false);
  });
});
