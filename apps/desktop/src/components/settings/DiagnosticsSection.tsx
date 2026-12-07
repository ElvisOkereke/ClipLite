import { useState } from "react";
import { DebugPanel } from "../DebugPanel";
import type { Settings } from "../../types";

/** Nothing here is a setting. */
export const FIELDS: (keyof Settings)[] = [];

/** Collapsed by default: the panel polls the backend every second while shown. */
export function DiagnosticsSection() {
  const [open, setOpen] = useState(false);
  return (
    <section className="settings-section" aria-labelledby="set-diag">
      <h3 id="set-diag">Diagnostics</h3>
      <div className="card">
        <button type="button" className="btn btn-sm" aria-expanded={open} aria-controls="diag-body"
          onClick={() => setOpen(o => !o)}>
          {open ? "Hide hotkey diagnostics" : "Show hotkey diagnostics"}
        </button>
        {open && <div id="diag-body" style={{ marginTop: 10 }}><DebugPanel /></div>}
      </div>
    </section>
  );
}
