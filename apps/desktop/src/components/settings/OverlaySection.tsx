import type { OverlayCorner, Settings } from "../../types";
import type { SectionProps } from "./types";

export const FIELDS: (keyof Settings)[] = ["overlay_enabled", "overlay_corner", "overlay_rec_timer", "overlay_sound"];

const CORNERS: { value: OverlayCorner; label: string }[] = [
  { value: "top-left", label: "Top left" },
  { value: "top-right", label: "Top right" },
  { value: "bottom-left", label: "Bottom left" },
  { value: "bottom-right", label: "Bottom right" },
];

export function OverlaySection({ s, update }: SectionProps) {
  return (
    <section className="settings-section" aria-labelledby="set-overlay">
      <h3 id="set-overlay">Overlay</h3>
      <div className="card">
        <div className="form-row">
          <input id="set-overlay-on" type="checkbox" checked={s.overlay_enabled}
            onChange={e => update("overlay_enabled", e.target.checked)} />
          <label htmlFor="set-overlay-on">Show in-game pop-ups</label>
        </div>

        <fieldset className="form-row" style={{ border: 0, padding: 0, margin: "0 0 10px" }} disabled={!s.overlay_enabled}>
          <legend className="form-label" style={{ padding: 0, float: "left", minWidth: 120 }}>Corner</legend>
          {CORNERS.map(c => (
            <label key={c.value} style={{ display: "inline-flex", gap: 4, alignItems: "center" }}>
              <input type="radio" name="overlay-corner" value={c.value}
                checked={s.overlay_corner === c.value}
                onChange={() => update("overlay_corner", c.value)} />
              {c.label}
            </label>
          ))}
        </fieldset>

        <div className="form-row">
          <input id="set-overlay-rec" type="checkbox" checked={s.overlay_rec_timer} disabled={!s.overlay_enabled}
            onChange={e => update("overlay_rec_timer", e.target.checked)} />
          <label htmlFor="set-overlay-rec">Show REC timer while recording</label>
        </div>

        <div className="form-row">
          <input id="set-overlay-sound" type="checkbox" checked={s.overlay_sound}
            onChange={e => update("overlay_sound", e.target.checked)} />
          <label htmlFor="set-overlay-sound">Play a sound cue on save, start and stop</label>
        </div>

        <p className="form-hint">
          Games in exclusive fullscreen can't show pop-ups. Turn on the sound cue to hear when a clip is saved.
          The sound will also be recorded in clips that include system audio.
        </p>
      </div>
    </section>
  );
}
