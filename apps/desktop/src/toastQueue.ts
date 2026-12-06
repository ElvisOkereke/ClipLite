/** Toast list bookkeeping (pure; unit-tested in toastQueue.test.ts). */

export interface QueuedToast { id: number; open: boolean; duration?: number }

/** Add `item`, dropping closed toasts and, while more than `max` remain, the
 *  oldest one that would time out anyway. Sticky toasts (duration Infinity)
 *  stay until the user dismisses them. */
export function enqueueToast<T extends QueuedToast>(items: T[], item: T, max: number): T[] {
  const next = [...items.filter(i => i.open), item];
  while (next.length > max) {
    const idx = next.findIndex(i => i !== item && i.duration !== Infinity);
    if (idx < 0) break;
    next.splice(idx, 1);
  }
  return next;
}
