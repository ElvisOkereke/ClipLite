import { formatClock } from "../format";
import type { OverlayNotice } from "../types";

export const CARD_MS = 3000;
export const MAX_CARDS = 3;

export type Card = { key: string; notice: OverlayNotice; expiresAt: number };
export type CardText = { title: string; detail?: string; tone: "ok" | "info" | "error" };

let counter = 0;

/** Add a card (cap 3, oldest evicted). `thumbnailReady` instead attaches its
 *  thumbnail to the matching clip card (keeping its key and expiry); with no
 *  such card it is dropped. */
export function addCard(cards: Card[], notice: OverlayNotice, now: number): Card[] {
  if (notice.kind === "thumbnailReady") {
    const { id, thumbnail } = notice;
    return cards.map(c =>
      c.notice.kind === "clipSaved" && c.notice.id === id ? { ...c, notice: { ...c.notice, thumbnail } } : c);
  }
  return [...cards, { key: `c${counter++}`, notice, expiresAt: now + CARD_MS }].slice(-MAX_CARDS);
}

export type CardsState = { cards: Card[]; pending: Record<string, string> };
const MAX_PENDING = 10;

/** `addCard` plus memory of a thumbnail that beat its clip's notice here: it
 *  is applied when the matching `clipSaved` arrives. */
export function applyNotice(st: CardsState, notice: OverlayNotice, now: number): CardsState {
  if (notice.kind === "thumbnailReady") {
    const hit = st.cards.some(c => c.notice.kind === "clipSaved" && c.notice.id === notice.id);
    if (hit) return { ...st, cards: addCard(st.cards, notice, now) };
    const entries = Object.entries({ ...st.pending, [notice.id]: notice.thumbnail }).slice(-MAX_PENDING);
    return { ...st, pending: Object.fromEntries(entries) };
  }
  if (notice.kind === "clipSaved" && notice.id in st.pending) {
    const { [notice.id]: thumbnail, ...pending } = st.pending;
    return { cards: addCard(st.cards, { ...notice, thumbnail }, now), pending };
  }
  return { ...st, cards: addCard(st.cards, notice, now) };
}

export const expire = (cards: Card[], now: number): Card[] => cards.filter(c => c.expiresAt > now);

export function cardText(n: OverlayNotice): CardText {
  switch (n.kind) {
    case "clipSaved": {
      const parts = [n.secs != null ? formatClock(n.secs) : null, n.app, n.shortcut].filter((p): p is string => !!p);
      return { title: "Clip saved", detail: parts.length ? parts.join(" · ") : undefined, tone: "ok" };
    }
    case "recordingStarted": return { title: "Recording started", tone: "ok" };
    case "recordingStopped": return { title: "Recording saved", detail: n.filename, tone: "ok" };
    case "recordingPaused": return { title: "Recording paused", tone: "info" };
    case "recordingResumed": return { title: "Recording resumed", tone: "info" };
    case "bufferOn": return { title: "Replay buffer on", detail: `Last ${formatClock(n.secs)}`, tone: "info" };
    case "bufferOff": return { title: "Replay buffer off", tone: "info" };
    case "captureRestarted": return { title: "Capture restarted", tone: "info" };
    case "error": return { title: "Couldn't do that", detail: n.message, tone: "error" };
    case "thumbnailReady": return { title: "", tone: "info" }; // never shown as a card
  }
}
