/**
 * Overlay window entry (overlay.html). Minimal renderer: lists notices as
 * text and shows the REC state. Rust shows/positions the window; this page
 * only draws. After every event it handles while nothing is on screen (and
 * whenever the screen becomes empty) it calls `hide_overlay` with the last
 * seq it saw, so Rust can ignore a hide that a newer event has overtaken.
 * No StrictMode: a double mount would register listeners and call
 * `overlay_ready` twice.
 */
import { useEffect, useState } from "react";
import ReactDOM from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { isNewerRec } from "./ordering";
import type { OverlayNotice, RecState, Stamped } from "../types";

const CARD_MS = 3000;
const MAX_CARDS = 3;

type Card = { key: number; notice: OverlayNotice };

const warn = (what: string) => (e: unknown) => console.warn(`overlay: ${what} failed`, e);

function OverlayApp() {
  const [cards, setCards] = useState<Card[]>([]);
  const [rec, setRec] = useState<RecState | null>(null);
  // Highest seq seen (events can arrive out of order); bumps rerun the hide effect.
  const [lastSeq, setLastSeq] = useState(0);

  useEffect(() => {
    let next = 0;
    let lastRecSeq = 0;
    const timers = new Set<ReturnType<typeof setTimeout>>();
    const unlisten = Promise.all([
      listen<Stamped<OverlayNotice>>("overlay-notice", ({ payload }) => {
        const { seq, ...notice } = payload;
        setLastSeq(prev => Math.max(prev, seq));
        if (notice.kind === "thumbnailReady") return; // T3 attaches it to its card
        const key = next++;
        setCards(cs => [...cs, { key, notice }].slice(-MAX_CARDS));
        const t = setTimeout(() => {
          timers.delete(t);
          setCards(cs => cs.filter(c => c.key !== key));
        }, CARD_MS);
        timers.add(t);
      }),
      listen<Stamped<RecState>>("overlay-rec", ({ payload }) => {
        const { seq, ...state } = payload;
        setLastSeq(prev => Math.max(prev, seq));
        if (!isNewerRec(seq, lastRecSeq)) return; // an older snapshot arrived late
        lastRecSeq = seq;
        setRec(state);
      }),
    ]);
    // Listeners first, then tell Rust to flush what it queued.
    unlisten.then(() => invoke("overlay_ready")).catch(warn("overlay_ready"));
    return () => {
      timers.forEach(clearTimeout);
      unlisten.then(fns => fns.forEach(f => f())).catch(warn("unlisten"));
    };
  }, []);

  const chip = rec?.recording ?? false;
  const empty = cards.length === 0 && !chip;
  useEffect(() => {
    if (empty) invoke("hide_overlay", { seq: lastSeq }).catch(warn("hide_overlay"));
  }, [empty, lastSeq]);

  return (
    <div style={{ font: "13px sans-serif", color: "#fff", padding: 4 }}>
      {chip && <div style={{ background: "rgba(0,0,0,.7)", padding: "2px 6px" }}>{rec?.paused ? "PAUSED" : "REC"}</div>}
      {cards.map(c => (
        <div key={c.key} style={{ background: "rgba(0,0,0,.7)", marginTop: 4, padding: "4px 6px" }}>
          {c.notice.kind === "clipSaved" && c.notice.secs != null
            ? `clipSaved ${Math.round(c.notice.secs)}s`
            : c.notice.kind}
        </div>
      ))}
    </div>
  );
}

ReactDOM.createRoot(document.getElementById("root")!).render(<OverlayApp />);
