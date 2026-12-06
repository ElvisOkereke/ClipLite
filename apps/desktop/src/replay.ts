/** Replay-buffer UI helpers (pure; unit-tested in replay.test.ts). */

/** Backend message (`recorder::NOTHING_NEW`) for a save with nothing buffered. */
export const NOTHING_NEW = "Nothing new since the last clip";

/** Status line for a failed save, and whether the buffer is known to be fine. */
export function replaySaveFailure(e: unknown): { status: string; bufferOk: boolean } {
  const msg = e instanceof Error ? e.message : String(e);
  if (msg === NOTHING_NEW) return { status: NOTHING_NEW, bufferOk: true };
  return { status: `Replay save error: ${msg}`, bufferOk: false };
}

export interface EngineRestartedEvent { reason: string; restarts: number; notify?: boolean }

/** Only the first restart of a streak is announced (the backend decides). */
export function shouldAnnounceRestart(e: EngineRestartedEvent | null | undefined): boolean {
  return e?.notify !== false;
}

/** Replay buffer lengths offered in the UI (0 = off). */
export const REPLAY_OPTIONS = [
  { label: "Off",   secs: 0   },
  { label: "1 min", secs: 60  },
  { label: "2 min", secs: 120 },
  { label: "3 min", secs: 180 },
  { label: "5 min", secs: 300 },
] as const;

/** The configured buffer length; a value the UI doesn't offer counts as off. */
export function replayTargetSecs(configured: number): number {
  return REPLAY_OPTIONS.some(o => o.secs === configured) ? configured : 0;
}
