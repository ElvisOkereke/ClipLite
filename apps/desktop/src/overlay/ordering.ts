/**
 * `overlay-rec` events can reach the page out of order (Rust sends them after
 * releasing its lock). Apply one only if its seq is above the last applied
 * `overlay-rec` seq, so an older REC snapshot never overwrites a newer one.
 */
export const isNewerRec = (seq: number, lastAppliedSeq: number): boolean => seq > lastAppliedSeq;
