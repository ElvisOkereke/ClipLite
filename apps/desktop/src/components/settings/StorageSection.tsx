import { open } from "@tauri-apps/plugin-dialog";
import type { Settings } from "../../types";
import type { SectionProps } from "./types";

export const FIELDS: (keyof Settings)[] = [
  "output_dir", "filename_template", "replay_output_dir", "replay_filename_template",
];

/** Tokens `Settings::apply_template` (settings.rs) replaces, for both templates. */
export const TEMPLATE_TOKENS: { token: string; example: string }[] = [
  { token: "{datetime}", example: "20240101_143022" },
  { token: "{date}", example: "20240101" },
  { token: "{time}", example: "143022" },
  { token: "{app}", example: "recorded app's name" },
];

export function StorageSection({ s, update }: SectionProps) {
  const browse = async (key: "output_dir" | "replay_output_dir") => {
    const dir = await open({ directory: true, defaultPath: s[key] || s.output_dir || undefined });
    if (typeof dir === "string") update(key, dir);
  };

  return (
    <section className="settings-section" aria-labelledby="set-storage">
      <h3 id="set-storage">Storage</h3>
      <div className="card">
        <div className="form-row">
          <label className="form-label" htmlFor="set-out">Recordings folder</label>
          <input id="set-out" type="text" style={{ flex: 1 }} value={s.output_dir}
            onChange={e => update("output_dir", e.target.value)} />
          <button type="button" className="btn btn-sm" onClick={() => browse("output_dir")}>Browse</button>
        </div>
        <div className="form-row">
          <label className="form-label" htmlFor="set-out-name">Recording filename</label>
          <input id="set-out-name" type="text" style={{ flex: 1 }} value={s.filename_template}
            placeholder="recording_{datetime}" onChange={e => update("filename_template", e.target.value)} />
        </div>

        <div className="form-row">
          <label className="form-label" htmlFor="set-rep-out"
            title="Leave empty to save replay clips next to recordings.">Replay clips folder</label>
          <input id="set-rep-out" type="text" style={{ flex: 1 }} value={s.replay_output_dir}
            placeholder={`Same as recordings (${s.output_dir || "~/Videos/ClipLite"})`}
            onChange={e => update("replay_output_dir", e.target.value)} />
          <button type="button" className="btn btn-sm" onClick={() => browse("replay_output_dir")}>Browse</button>
        </div>
        <div className="form-row">
          <label className="form-label" htmlFor="set-rep-name">Replay filename</label>
          <input id="set-rep-name" type="text" style={{ flex: 1 }} value={s.replay_filename_template}
            placeholder="replay_{datetime}" onChange={e => update("replay_filename_template", e.target.value)} />
        </div>

        <p className="form-hint">
          Filename tokens:{" "}
          {TEMPLATE_TOKENS.map(t => (
            <span key={t.token}><code>{t.token}</code> {t.example}{" · "}</span>
          ))}
          the .mp4 extension is added for you.
        </p>
      </div>
    </section>
  );
}
