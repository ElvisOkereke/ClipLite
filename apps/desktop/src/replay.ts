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
