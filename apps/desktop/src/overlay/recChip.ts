import { formatClock } from "../format";
import type { RecState } from "../types";

/** RecState plus, while paused, the elapsed seconds frozen when it arrived. */
export type Rec = RecState & { frozenSecs: number | null };

const elapsedSecs = (r: RecState, now: number) =>
  Math.max(0, (now - (r.startedAtMs ?? now) - r.pausedTotalMs) / 1000);

/** Fold an `overlay-rec` snapshot received at `now`. While paused Rust's
 *  `pausedTotalMs` already includes the running pause, so the value computed
 *  here is the elapsed time at the pause (and a resend gives the same value). */
export const foldRec = (state: RecState, now: number): Rec =>
  ({ ...state, frozenSecs: state.paused ? elapsedSecs(state, now) : null });

export const recChipText = (rec: Rec, now: number): string =>
  rec.paused ? "PAUSED" : `REC ${formatClock(rec.frozenSecs ?? elapsedSecs(rec, now))}`;
