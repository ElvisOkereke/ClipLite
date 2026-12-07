import { useEffect, useState, type ReactElement, type ReactNode } from "react";
import * as Tooltip from "@radix-ui/react-tooltip";
import { describeHotkeys } from "../api";
import { splitDisplay } from "../hotkeys";
import { formatClock } from "../format";
import type { Capture } from "../capture";

interface Props {
  capture: Capture;
  hotkeys: Record<string, string>;
  onOpenSettings: () => void;
}

function Tip({ label, children }: { label: ReactNode; children: ReactElement }) {
  return (
    <Tooltip.Root>
      <Tooltip.Trigger asChild>{children}</Tooltip.Trigger>
      <Tooltip.Portal>
        <Tooltip.Content className="tooltip" side="bottom" sideOffset={6} collisionPadding={8}>
          {label}
        </Tooltip.Content>
      </Tooltip.Portal>
    </Tooltip.Root>
  );
}

/** Display string of the bound `replay_save` shortcut, or "" when unbound/invalid. */
export function useSaveShortcut(hotkeys: Record<string, string>): string {
  const [display, setDisplay] = useState("");
  useEffect(() => {
    let current = true;
    if (!hotkeys.replay_save?.trim()) { setDisplay(""); return; }
    describeHotkeys({ replay_save: hotkeys.replay_save })
      .then(d => { if (current) setDisplay(d.replay_save?.valid ? d.replay_save.display : ""); })
      .catch(() => { if (current) setDisplay(""); });
    return () => { current = false; };
  }, [hotkeys.replay_save]);
  return display;
}

function GearIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2"
      strokeLinecap="round" strokeLinejoin="round" aria-hidden>
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06A1.65 1.65 0 0 0 4.68 15a1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06A1.65 1.65 0 0 0 9 4.68a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z" />
    </svg>
  );
}

/** Slim capture bar shown on every screen: buffer, Save clip, Record, settings. */
export function TopBar({ capture: c, hotkeys, onOpenSettings }: Props) {
  const saveKeys = useSaveShortcut(hotkeys);
  const target = c.bufferTargetSecs;
  const filled = Math.min(c.bufferedSecs, target);
  const pct = target > 0 ? Math.round((filled / target) * 100) : 0;

  const bufferTip = target === 0 && !c.bufferOn
    ? "Replay buffer is off. Choose a length in Settings."
    : c.bufferOn
      ? `Click to stop the replay buffer${c.restarts > 0 ? ` · capture restarted ${c.restarts}×` : ""}`
      : "Click to start the replay buffer";

  return (
    <header className="topbar">
      <div className="brand"><i aria-hidden />ClipLite</div>

      <Tip label={bufferTip}>
        <button
          type="button"
          className={`buffer${c.bufferOn ? " on" : ""}`}
          aria-pressed={c.bufferOn}
          aria-label={c.bufferOn ? "Replay buffer on" : "Replay buffer off"}
          disabled={c.bufferBusy}
          onClick={() => (target === 0 && !c.bufferOn ? onOpenSettings() : void c.toggleBuffer())}
        >
          <span className="dot" aria-hidden />
          <b>{c.bufferOn ? "Replay buffer on" : "Replay buffer off"}</b>
          {target > 0 && (
            <>
              <span className="meter" role="meter" aria-label="Buffered" aria-valuemin={0}
                aria-valuemax={target} aria-valuenow={Math.round(filled)}>
                <span style={{ width: `${c.bufferOn ? pct : 0}%` }} />
              </span>
              <small>{formatClock(c.bufferOn ? filled : 0)} / {formatClock(target)}</small>
            </>
          )}
        </button>
      </Tip>

      <div className="spacer" />

      {(() => {
        const save = (
          // span keeps the tooltip working while the button is disabled
          <span className="tip-wrap">
            <button type="button" className="btn primary" onClick={() => void c.saveClip()}
              disabled={!c.bufferOn || c.bufferBusy}>
              Save clip
              {saveKeys && <kbd className="kc">{splitDisplay(saveKeys).join("+")}</kbd>}
            </button>
          </span>
        );
        // No tooltip while the length is Off (there is no "last 0:00" to save).
        if (target === 0) return save;
        return (
          <Tip label={c.bufferOn ? `Save the last ${formatClock(target)} as a clip` : "Start the replay buffer first"}>
            {save}
          </Tip>
        );
      })()}

      {c.recording ? (
        <div className={`rec-group${c.paused ? " paused" : ""}`} role="group" aria-label="Recording">
          <span className="rec-timer" aria-live="off">
            <i aria-hidden />{c.paused ? "PAUSED" : "REC"} <span className="mono">{formatClock(c.elapsedSecs)}</span>
          </span>
          <button type="button" className="btn" onClick={() => void c.pauseResume()} disabled={c.busy}>
            {c.paused ? "Resume" : "Pause"}
          </button>
          <button type="button" className="btn stop" onClick={() => void c.stopRecording()} disabled={c.busy}>
            Stop
          </button>
        </div>
      ) : (
        <button type="button" className="btn rec" onClick={() => void c.startRecording()} disabled={c.busy}>
          {c.busy ? (c.stopping ? "Saving…" : "Starting…") : "Record"}
        </button>
      )}

      <Tip label="Settings">
        <button type="button" className="icon-btn" aria-label="Settings" onClick={onOpenSettings}>
          <GearIcon />
        </button>
      </Tip>
    </header>
  );
}
