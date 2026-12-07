/** Settings the UI never edits: the recorder always writes MP4 (Rust resets
 *  any other `default_format`), and no keystroke overlay exists yet. They are
 *  stored and round-tripped unchanged by every save. */
export const PRESERVED_FIELDS = ["default_format", "show_keystroke_hud"] as const;

/** Overlay settings: stored and round-tripped; no UI edits them until the
 *  Overlay section exists (it then declares them as its FIELDS). */
export const OVERLAY_FIELDS_PENDING = ["overlay_enabled", "overlay_corner", "overlay_rec_timer", "overlay_sound"] as const;
