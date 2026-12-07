import { HotkeyRecorder } from "../HotkeyRecorder";
import type { Settings } from "../../types";

export const FIELDS: (keyof Settings)[] = ["hotkeys"];

interface Props {
  hotkeys: Record<string, string>;
  onChange: (action: string, canonical: string) => void;
  /** Bumps after a save so the recorder re-reads hotkey status. */
  refreshKey: number;
}

export function HotkeysSection({ hotkeys, onChange, refreshKey }: Props) {
  return (
    <section className="settings-section" aria-labelledby="set-hotkeys">
      <h3 id="set-hotkeys">Hotkeys</h3>
      <div className="card">
        <HotkeyRecorder hotkeys={hotkeys} onChange={onChange} refreshKey={refreshKey} />
      </div>
    </section>
  );
}
