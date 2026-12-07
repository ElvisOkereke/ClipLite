/**
 * Overlay window entry (overlay.html). Minimal renderer: lists notices as
 * text and shows the REC state. Rust shows/positions the window; this page
 * only draws, and asks Rust to hide it when nothing is on screen.
 */
import React, { useEffect, useState } from "react";
import ReactDOM from "react-dom/client";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import type { OverlayNotice, RecState } from "../types";

const CARD_MS = 3000;
const MAX_CARDS = 3;

type Card = { key: number; notice: OverlayNotice };

function OverlayApp() {
  const [cards, setCards] = useState<Card[]>([]);
  const [rec, setRec] = useState<RecState | null>(null);

  useEffect(() => {
    let next = 0;
    const timers = new Set<ReturnType<typeof setTimeout>>();
    const unlisten = Promise.all([
      listen<OverlayNotice>("overlay-notice", ({ payload }) => {
        const key = next++;
        setCards(cs => [...cs, { key, notice: payload }].slice(-MAX_CARDS));
        const t = setTimeout(() => {
          timers.delete(t);
          setCards(cs => cs.filter(c => c.key !== key));
        }, CARD_MS);
        timers.add(t);
      }),
      listen<RecState>("overlay-rec", ({ payload }) => setRec(payload)),
    ]);
    // Listeners first, then tell Rust to flush what it queued.
    unlisten.then(() => invoke("overlay_ready")).catch(() => {});
    return () => {
      timers.forEach(clearTimeout);
      unlisten.then(fns => fns.forEach(f => f())).catch(() => {});
    };
  }, []);

  const chip = rec?.recording ?? false;
  const empty = cards.length === 0 && !chip;
  useEffect(() => {
    if (empty) invoke("hide_overlay").catch(() => {});
  }, [empty]);

  return (
    <div style={{ font: "13px sans-serif", color: "#fff", padding: 4 }}>
      {chip && <div style={{ background: "rgba(0,0,0,.7)", padding: "2px 6px" }}>{rec?.paused ? "PAUSED" : "REC"}</div>}
      {cards.map(c => (
        <div key={c.key} style={{ background: "rgba(0,0,0,.7)", marginTop: 4, padding: "4px 6px" }}>
          {c.notice.kind}
        </div>
      ))}
    </div>
  );
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <OverlayApp />
  </React.StrictMode>
);
