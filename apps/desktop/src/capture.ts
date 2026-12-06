/** Capture state and actions for the top bar: status polling, the replay
 *  buffer and recording (moved out of the old recorder page). */
import { useEffect, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  getMonitors, getRecordingStatus, pauseRecording, resumeRecording, saveReplay,
  startRecording as apiStartRecording, startReplay, stopRecording as apiStopRecording, stopReplay,
} from "./api";
import type { AudioConfig, EncConfig, MonitorInfo, Region, Settings } from "./types";
import { QUALITY_PRESETS } from "./types";
import { replaySaveFailure, replayTargetSecs, shouldAnnounceRestart, type EngineRestartedEvent } from "./replay";
import { useToast } from "./components/Toasts";

export interface CaptureOptions {
  settings: Settings;
  /** Encoder detected at startup (cached in App; never re-detected here). */
  hwEncoder: string;
  /** Current audio selection, including session-only fallbacks. */
  audio: AudioConfig;
}

export interface Capture {
  bufferOn: boolean;
  bufferedSecs: number;
  bufferTargetSecs: number;
  recording: boolean;
  paused: boolean;
  elapsedSecs: number;
  /** A record/stop click is in flight. */
  busy: boolean;
  /** The in-flight click is a stop (the recording state already reads false). */
  stopping: boolean;
  /** A buffer toggle or save click is in flight. */
  bufferBusy: boolean;
  /** Engine restarts reported by the backend. */
  restarts: number;
  toggleBuffer(): Promise<void>;
  saveClip(): Promise<void>;
  startRecording(): Promise<void>;
  pauseResume(): Promise<void>;
  stopRecording(): Promise<void>;
}

const fileName = (p: string) => p.split(/[/\\]/).pop() ?? p;

export function useCapture({ settings, hwEncoder, audio }: CaptureOptions): Capture {
  const { toast } = useToast();
  const [monitors, setMonitors] = useState<MonitorInfo[]>([]);

  const [isRecording,  setIsRecording]  = useState(false);
  const [isPaused,     setIsPaused]     = useState(false);
  const [elapsedSecs,  setElapsedSecs]  = useState(0);
  const [busy,         setBusy]         = useState(false);
  const [stopping,     setStopping]     = useState(false);
  const [replayActive, setReplayActive] = useState(false);
  const [replayBusy,   setReplayBusy]   = useState(false);
  const [bufferedSecs, setBufferedSecs] = useState(0);
  const [restarts,     setRestarts]     = useState(0);

  const startedAtRef  = useRef<number>(0);
  const pausedDurRef  = useRef<number>(0);
  const pauseStartRef = useRef<number>(0);

  const bufferTargetSecs = replayTargetSecs(settings.replay_buffer_duration_secs);

  useEffect(() => { getMonitors().then(setMonitors).catch(() => {}); }, []);

  // ── Elapsed timer ─────────────────────────────────────────────────────────
  useEffect(() => {
    if (!isRecording) { setElapsedSecs(0); return; }
    const id = window.setInterval(() => {
      if (isPaused) return;
      setElapsedSecs(Math.max(0, (Date.now() - startedAtRef.current - pausedDurRef.current) / 1000));
    }, 250);
    return () => clearInterval(id);
  }, [isRecording, isPaused]);

  // ── Status sync ───────────────────────────────────────────────────────────
  // Hotkey actions run in Rust, so the backend is the source of truth: pull
  // its status every 3 s and immediately after a `hotkey-fired` event.
  const busyRef = useRef(busy); busyRef.current = busy;
  const replayBusyRef = useRef(replayBusy); replayBusyRef.current = replayBusy;
  const isRecordingRef = useRef(isRecording); isRecordingRef.current = isRecording;
  const isPausedRef = useRef(isPaused); isPausedRef.current = isPaused;
  const replayActiveRef = useRef(replayActive); replayActiveRef.current = replayActive;
  // epochRef is bumped by every local action; a poll that started before one
  // is stale and must not overwrite the state that action set.
  const epochRef = useRef(0);
  const syncRef = useRef<() => Promise<void>>(async () => {});
  syncRef.current = async () => {
    if (busy || replayBusy) return; // a click-driven action is mid-flight and will set the state itself
    const epoch = epochRef.current;
    try {
      const s = await getRecordingStatus();
      if (epoch !== epochRef.current || busyRef.current || replayBusyRef.current) return;
      const wasRecording = isRecordingRef.current;
      const wasPaused = isPausedRef.current;
      if (s.is_recording !== wasRecording) {
        setIsRecording(s.is_recording);
        if (s.is_recording) {
          startedAtRef.current = Date.now() - (s.elapsed_seconds ?? 0) * 1000;
          pausedDurRef.current = 0;
        } else {
          setElapsedSecs(0);
        }
      }
      const paused = s.is_recording && s.is_paused;
      if (paused !== wasPaused) {
        if (paused) pauseStartRef.current = Date.now();
        else if (wasRecording) pausedDurRef.current += Date.now() - pauseStartRef.current;
        setIsPaused(paused);
      }
      if (s.replay_active !== replayActiveRef.current) setReplayActive(s.replay_active);
      setBufferedSecs(s.buffered_secs ?? 0);
      setRestarts(s.restarts ?? 0);
    } catch { /* ignore */ }
  };
  useEffect(() => {
    syncRef.current(); // show the real state right away, not after the first 3 s
    const poll = window.setInterval(() => syncRef.current(), 3000);
    return () => clearInterval(poll);
  }, []);
  useEffect(() => {
    const p = listen("hotkey-fired", () => { syncRef.current(); });
    return () => { p.then(f => f()); };
  }, []);
  // A save may clear the buffer (Settings: "Start fresh"). Show the new fill
  // level right away, from button and hotkey saves alike; only the buffer
  // gauge is touched, so a click still in flight is not disturbed.
  useEffect(() => {
    const p = listen("replay-saved", async () => {
      try { setBufferedSecs((await getRecordingStatus()).buffered_secs ?? 0); } catch { /* next poll */ }
    });
    return () => { p.then(f => f()); };
  }, []);

  // Capture restarted underneath us (engine crash/respawn) — say so, unobtrusively.
  // Only the first restart of a streak (e.g. PC locked) is announced.
  useEffect(() => {
    const p = listen<EngineRestartedEvent>("engine-restarted", (e) => {
      if (shouldAnnounceRestart(e.payload)) toast({ title: "Capture restarted", kind: "info" });
    });
    return () => { p.then(f => f()); };
  }, [toast]);

  // ── Engine configs ────────────────────────────────────────────────────────
  const buildEncCfg = (): EncConfig => ({
    fps: settings.default_fps,
    quality_crf: QUALITY_PRESETS.find(p => p.crf === settings.default_quality_crf)?.crf ?? 28, // default High
    format: "mp4", // recording is always MP4
    hw_encoder: hwEncoder,
  });

  const buildRegion = (): Region => {
    const idx = settings.selected_monitor ?? 0;
    const m = monitors[idx] ?? { index: 0, x: 0, y: 0, width: 1920, height: 1080 };
    return { x: m.x ?? 0, y: m.y ?? 0, width: m.width ?? 1920, height: m.height ?? 1080, monitor: idx };
  };

  // ── Actions ───────────────────────────────────────────────────────────────
  // Every local action bumps the epoch before and after, so an in-flight
  // status poll can never overwrite what the action just set.
  const tracked = (f: () => Promise<void>) => async () => {
    epochRef.current++;
    try { await f(); } finally { epochRef.current++; }
  };

  const startInner = async () => {
    if (busy || isRecording) return;
    setBusy(true);
    try {
      await apiStartRecording(buildRegion(), audio, buildEncCfg());
      startedAtRef.current = Date.now(); pausedDurRef.current = 0;
      setIsRecording(true); setIsPaused(false);
    } catch (e) {
      toast({ title: "Couldn't start recording", detail: String(e), kind: "error" });
    } finally { setBusy(false); }
  };

  const stopInner = async () => {
    if (busy || !isRecording) return;
    setBusy(true); setStopping(true);
    setIsRecording(false); setIsPaused(false); setElapsedSecs(0);
    try {
      const path = await apiStopRecording();
      toast(path
        ? { title: "Recording saved", detail: fileName(path), kind: "success" }
        : { title: "Recording stopped", kind: "info" });
    } catch (e) {
      toast({ title: "Stop failed", detail: String(e), kind: "error" });
    } finally { setBusy(false); setStopping(false); }
  };

  const pauseResumeInner = async () => {
    if (!isRecording || busy) return;
    try {
      if (isPaused) {
        await resumeRecording();
        pausedDurRef.current += Date.now() - pauseStartRef.current;
        setIsPaused(false);
      } else {
        await pauseRecording();
        pauseStartRef.current = Date.now();
        setIsPaused(true);
      }
    } catch (e) {
      toast({ title: isPaused ? "Couldn't resume" : "Couldn't pause", detail: String(e), kind: "error" });
    }
  };

  const toggleInner = async () => {
    if (replayBusy) return;
    // A running buffer can always be stopped; starting needs a length.
    if (!replayActive && bufferTargetSecs === 0) {
      toast({ title: "Choose a replay buffer length in Settings first", kind: "info" });
      return;
    }
    setReplayBusy(true);
    try {
      if (replayActive) {
        await stopReplay();
        setReplayActive(false);
      } else {
        await startReplay(buildRegion(), audio, buildEncCfg());
        setReplayActive(true);
      }
    } catch (e) {
      toast({ title: "Replay buffer error", detail: String(e), kind: "error" });
    } finally { setReplayBusy(false); }
  };

  const saveInner = async () => {
    if (!replayActive || replayBusy) return;
    const secs = bufferTargetSecs;
    if (secs === 0) { toast({ title: "Set a replay duration first", kind: "info" }); return; }
    setReplayBusy(true);
    try {
      // Success is announced by the `replay-saved` event (UI and hotkey saves alike).
      await saveReplay(secs);
      // Buffer is auto-restarted on the backend — keep replayActive=true optimistically.
      // A status poll will correct it within 3s if restart actually failed.
      setReplayActive(true);
    } catch (e) {
      const f = replaySaveFailure(e);
      toast(f.bufferOk ? { title: f.status, kind: "info" } : { title: f.status, kind: "error" });
      // Otherwise the buffer state is unknown — let the status poll resolve it.
      if (!f.bufferOk) setReplayActive(false);
    } finally { setReplayBusy(false); }
  };

  return {
    bufferOn: replayActive,
    bufferedSecs,
    bufferTargetSecs,
    recording: isRecording,
    paused: isPaused,
    elapsedSecs,
    busy,
    stopping,
    bufferBusy: replayBusy,
    restarts,
    toggleBuffer: tracked(toggleInner),
    saveClip: tracked(saveInner),
    startRecording: tracked(startInner),
    pauseResume: tracked(pauseResumeInner),
    stopRecording: tracked(stopInner),
  };
}
