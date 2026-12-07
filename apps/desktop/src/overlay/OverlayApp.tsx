/**
 * In-game overlay: pop-up cards plus the REC chip, stacked in one corner
 * (chip above the cards). Rust shows/positions the window; this page only
 * draws. After every event it handles while nothing is on screen (and
 * whenever the screen becomes empty) it calls `hide_overlay` with the highest
 * seq seen, so Rust can ignore a hide that a newer event has overtaken.
 */
import { useEffect, useState } from "react";
import { invoke, convertFileSrc } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { formatClock } from "../format";
import { isNewerRec } from "./ordering";
import { addCard, expire, cardText, type Card } from "./cards";
import type { OverlayCorner, OverlayNotice, RecState, Settings, Stamped } from "../types";
import "./overlay.css";

const warn = (what: string) => (e: unknown) => console.warn(`overlay: ${what} failed`, e);

/** RecState plus, while paused, the elapsed seconds frozen when it arrived. */
type Rec = RecState & { frozenSecs: number | null };

const elapsedSecs = (r: RecState, now: number) =>
  Math.max(0, (now - (r.startedAtMs ?? now) - r.pausedTotalMs) / 1000);

export function OverlayApp() {
  const [cards, setCards] = useState<Card[]>([]);
  const [rec, setRec] = useState<Rec | null>(null);
  const [now, setNow] = useState(() => Date.now());
  const [corner, setCorner] = useState<OverlayCorner>("top-right");
  // Highest seq seen (events can arrive out of order); bumps rerun the hide effect.
  const [lastSeq, setLastSeq] = useState(0);

  useEffect(() => {
    let lastRecSeq = 0;
    // Corner decides which edge the stack hugs; re-read on events so a settings change applies.
    const refreshCorner = () =>
      invoke<Settings>("get_settings").then(s => setCorner(s.overlay_corner)).catch(warn("get_settings"));
    refreshCorner();
    const unlisten = Promise.all([
      listen<Stamped<OverlayNotice>>("overlay-notice", ({ payload }) => {
        const { seq, ...notice } = payload;
        setLastSeq(prev => Math.max(prev, seq));
        refreshCorner();
        const t = Date.now();
        setCards(cs => addCard(expire(cs, t), notice as OverlayNotice, t));
      }),
      listen<Stamped<RecState>>("overlay-rec", ({ payload }) => {
        const { seq, ...state } = payload;
        setLastSeq(prev => Math.max(prev, seq));
        if (!isNewerRec(seq, lastRecSeq)) return; // an older snapshot arrived late
        lastRecSeq = seq;
        const t = Date.now();
        setNow(t);
        setRec({ ...state, frozenSecs: state.paused ? elapsedSecs(state, t) : null });
      }),
    ]);
    // Listeners first, then tell Rust to flush what it queued.
    unlisten.then(() => invoke("overlay_ready")).catch(warn("overlay_ready"));
    return () => { unlisten.then(fns => fns.forEach(f => f())).catch(warn("unlisten")); };
  }, []);

  // One timer for the earliest card expiry.
  useEffect(() => {
    if (cards.length === 0) return;
    const next = Math.min(...cards.map(c => c.expiresAt));
    const t = setTimeout(() => setCards(cs => expire(cs, Date.now())), Math.max(0, next - Date.now()));
    return () => clearTimeout(t);
  }, [cards]);

  // Chip ticks once per second while recording and not paused (no rAF).
  const ticking = !!rec?.recording && !rec.paused;
  useEffect(() => {
    if (!ticking) return;
    const id = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(id);
  }, [ticking]);

  const chip = rec?.recording ?? false;
  const empty = cards.length === 0 && !chip;
  useEffect(() => {
    if (empty) invoke("hide_overlay", { seq: lastSeq }).catch(warn("hide_overlay"));
  }, [empty, lastSeq]);

  const [vert, side] = corner.split("-");
  return (
    <div className={`stack ${vert} ${side}`}>
      {rec && chip && (
        <div className={`rec-chip${rec.paused ? " paused" : ""}`}>
          <i />
          <span>{rec.paused ? "PAUSED" : `REC ${formatClock(rec.frozenSecs ?? elapsedSecs(rec, now))}`}</span>
        </div>
      )}
      {cards.map(c => {
        const text = cardText(c.notice);
        const thumb = c.notice.kind === "clipSaved" ? c.notice.thumbnail : null;
        return (
          <div key={c.key} className={`toast ${text.tone}`}>
            {thumb && <img className="tt" src={convertFileSrc(thumb)} alt="" />}
            <div className="txt">
              <b>{text.title}</b>
              {text.detail && <small>{text.detail}</small>}
            </div>
            <span className="bar" />
          </div>
        );
      })}
    </div>
  );
}
