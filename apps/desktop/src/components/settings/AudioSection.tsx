import { AudioSettings, type AudioDevices } from "../AudioSettings";
import type { Settings } from "../../types";

/** Devices save immediately (AudioSettings -> persist), not with the footer's Save. */
export const FIELDS: (keyof Settings)[] = ["mic_device", "mic_device_id", "sys_audio_device", "sys_audio_device_id"];

export function AudioSection({ audio, recording }: { audio: AudioDevices; recording: boolean }) {
  return (
    <section className="settings-section" aria-labelledby="set-audio">
      <h3 id="set-audio">Audio</h3>
      <AudioSettings audio={audio} disabled={recording} />
      <p className="form-hint">Audio choices apply immediately.</p>
    </section>
  );
}
