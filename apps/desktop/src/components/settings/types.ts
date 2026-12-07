import type { Settings } from "../../types";

/** What every section gets: the draft and a keyed updater. */
export interface SectionProps {
  s: Settings;
  update: <K extends keyof Settings>(key: K, value: Settings[K]) => void;
}
