/** Right-hand panel for the selected clip: player, trim handles, export,
 *  facts, tags and actions. Trim/export used to be the TrimDialog modal. */
import { useCallback, useEffect, useRef, useState, type KeyboardEvent, type PointerEvent, type Ref } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import * as DropdownMenu from "@radix-ui/react-dropdown-menu";
import type { Clip, ExportFormat } from "../../types";
import { EXPORT_FORMATS } from "../../types";
import { appName, dayLabel, displayTitle } from "../../library";
import { formatBytes, formatClock, formatLocalTime } from "../../format";
import { InlineRename } from "./ClipCard";
import type { ClipActions } from "./ClipMenu";
import { releaseVideo } from "./media";

/** Trim handles stay at least this far apart (seconds). */
export const MIN_TRIM_SECS = 1;

interface Props {
  clip: Clip;
  now: Date;
  actions: ClipActions;
  renaming: boolean;
  onCommitRename(c: Clip, title: string): void;
  onCancelRename(): void;
  /** The panel `<video>`; the library pauses or releases it. */
  videoRef: Ref<HTMLVideoElement>;
  /** The file is being renamed or deleted: show no video source. */
  suspended: boolean;
  /** The panel video started playing (the hover preview must stop). */
  onPlay(): void;
  onClose(): void;
  onExport(c: Clip, start: number, end: number, format: ExportFormat): Promise<void>;
  onTagsChange(c: Clip, tags: string[]): Promise<void>;
}

export const parseTags = (s: string) => s.split(",").map(t => t.trim()).filter(Boolean);

/** About one handle width in px (styles.css `.scrub .handle`, plus a little slack). */
const HANDLE_PX = 12;

const clamp = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, v));
const snap = (v: number) => Math.round(v * 10) / 10;

function TrimBar({ duration, start, end, playhead, onChange, onSeek }: {
  duration: number; start: number; end: number; playhead: number;
  onChange(start: number, end: number): void; onSeek(t: number): void;
}) {
  const track = useRef<HTMLDivElement>(null);
  /** "pick": the handles overlap; the first move's direction chooses one. */
  const drag = useRef<"start" | "end" | "pick" | null>(null);
  const downX = useRef(0);
  const usable = duration >= MIN_TRIM_SECS;
  const pct = (t: number) => (duration > 0 ? (clamp(t, 0, duration) / duration) * 100 : 0);
  const timeAt = (clientX: number) => {
    const r = track.current?.getBoundingClientRect();
    if (!r || r.width === 0) return 0;
    return snap(clamp(((clientX - r.left) / r.width) * duration, 0, duration));
  };
  const move = (which: "start" | "end", t: number) => {
    if (which === "start") {
      const s = clamp(t, 0, end - MIN_TRIM_SECS);
      onChange(s, end); onSeek(s);
    } else {
      const e = clamp(t, start + MIN_TRIM_SECS, duration);
      onChange(start, e); onSeek(e);
    }
  };
  const handleProps = (which: "start" | "end") => ({
    role: "slider",
    tabIndex: usable ? 0 : -1,
    "aria-label": which === "start" ? "Trim start" : "Trim end",
    "aria-valuemin": which === "start" ? 0 : start + MIN_TRIM_SECS,
    "aria-valuemax": which === "start" ? end - MIN_TRIM_SECS : duration,
    "aria-valuenow": which === "start" ? start : end,
    "aria-valuetext": formatClock(which === "start" ? start : end),
    "aria-disabled": !usable,
    className: `handle ${which}`,
    style: { left: `${pct(which === "start" ? start : end)}%` },
    onPointerDown: (e: PointerEvent<HTMLDivElement>) => {
      if (!usable) return;
      e.stopPropagation();
      e.currentTarget.setPointerCapture(e.pointerId);
      // With the handles (nearly) on top of each other only one is grabbable,
      // so let the drag direction decide: left moves start, right moves end.
      const w = track.current?.getBoundingClientRect().width ?? 0;
      const gapPx = duration > 0 ? ((end - start) / duration) * w : 0;
      drag.current = gapPx < HANDLE_PX ? "pick" : which;
      downX.current = e.clientX;
    },
    onPointerMove: (e: PointerEvent<HTMLDivElement>) => {
      if (drag.current === "pick") {
        const dx = e.clientX - downX.current;
        if (Math.abs(dx) < 2) return;
        drag.current = dx < 0 ? "start" : "end";
      }
      if (drag.current === "start" || drag.current === "end") move(drag.current, timeAt(e.clientX));
    },
    onPointerUp: () => { drag.current = null; },
    onPointerCancel: () => { drag.current = null; },
    onKeyDown: (e: KeyboardEvent<HTMLDivElement>) => {
      if (!usable) return;
      const step = e.shiftKey ? 5 : 1;
      const cur = which === "start" ? start : end;
      let t: number | null = null;
      if (e.key === "ArrowLeft" || e.key === "ArrowDown") t = cur - step;
      else if (e.key === "ArrowRight" || e.key === "ArrowUp") t = cur + step;
      else if (e.key === "Home") t = 0;
      else if (e.key === "End") t = duration;
      if (t === null) return;
      e.preventDefault();
      move(which, snap(t));
    },
  });

  return (
    <div className="scrub" ref={track}
      onPointerDown={e => { if (duration > 0) onSeek(timeAt(e.clientX)); }}>
      <div className="track" />
      <div className="range" style={{ left: `${pct(start)}%`, width: `${pct(end) - pct(start)}%` }} />
      <div className="head" style={{ left: `${pct(playhead)}%` }} aria-hidden />
      <div {...handleProps("start")} />
      <div {...handleProps("end")} />
    </div>
  );
}

function TagEditor({ tags, onChange }: { tags: string[]; onChange(next: string[]): void }) {
  const [adding, setAdding] = useState(false);
  const [draft, setDraft] = useState("");
  const commit = () => {
    const t = draft.trim().replace(/,/g, " ");
    setDraft(""); setAdding(false);
    if (t && !tags.some(x => x.toLowerCase() === t.toLowerCase())) onChange([...tags, t]);
  };
  return (
    <div className="tags">
      {tags.map(t => (
        <span key={t} className="tag">
          {t}
          <button type="button" aria-label={`Remove tag ${t}`} onClick={() => onChange(tags.filter(x => x !== t))}>×</button>
        </span>
      ))}
      {adding ? (
        <input className="tag-input" type="text" autoFocus aria-label="New tag" value={draft} maxLength={40}
          onChange={e => setDraft(e.target.value)}
          onKeyDown={e => {
            e.stopPropagation();
            if (e.key === "Enter") { e.preventDefault(); commit(); }
            else if (e.key === "Escape") { e.preventDefault(); setDraft(""); setAdding(false); }
          }}
          onBlur={commit} />
      ) : (
        <button type="button" className="tag add" onClick={() => setAdding(true)}>+ tag</button>
      )}
    </div>
  );
}

export function DetailPanel(p: Props) {
  const { clip: c, now, actions: a } = p;
  const [videoDur, setVideoDur] = useState(0);
  const duration = c.duration_s > 0 ? c.duration_s : videoDur;
  const [start, setStart] = useState(0);
  const [end, setEnd] = useState(duration);
  const [playhead, setPlayhead] = useState(0);
  const [videoFailed, setVideoFailed] = useState(false);
  const [exporting, setExporting] = useState(false);
  const localVideo = useRef<HTMLVideoElement | null>(null);

  // A duration learned from the video (rows without ffprobe data) resets the end handle.
  useEffect(() => { setEnd(e => (e <= 0 || e > duration ? duration : e)); }, [duration]);
  useEffect(() => { setVideoFailed(false); }, [c.filepath]);

  const outerRef = p.videoRef;
  const setVideo = useCallback((el: HTMLVideoElement | null) => {
    // Unmounting (clip switched, panel closed): drop the file handle now.
    if (!el) releaseVideo(localVideo.current);
    localVideo.current = el;
    if (typeof outerRef === "function") outerRef(el);
    else if (outerRef) (outerRef as { current: HTMLVideoElement | null }).current = el;
  }, [outerRef]);
  const seek = (t: number) => {
    const v = localVideo.current;
    if (v && v.readyState > 0) v.currentTime = t;
    setPlayhead(t);
  };

  const title = displayTitle(c, now);
  const trimmed = start > 0.05 || end < duration - 0.05;
  const canExport = !c.missing && duration >= MIN_TRIM_SECS && !exporting;
  const saved = `${dayLabel(c.created_at, now)} ${formatLocalTime(c.created_at, now)}`;
  const tags = parseTags(c.tags);
  const src = c.missing || p.suspended ? undefined : convertFileSrc(c.filepath);

  const doExport = async (fmt: ExportFormat) => {
    setExporting(true);
    try { await p.onExport(c, start, end, fmt); } finally { setExporting(false); }
  };

  return (
    <aside className="detail" aria-label="Clip details"
      onKeyDown={e => {
        // Esc closes the panel from anywhere inside it (inputs and menus handle their own Esc).
        // In fullscreen, Esc only leaves fullscreen.
        if (e.key === "Escape" && !e.defaultPrevented && !document.fullscreenElement) { e.preventDefault(); p.onClose(); }
      }}>
      <div className="detail-head">
        {p.renaming ? (
          <InlineRename className="detail-rename" initial={title}
            onSave={v => p.onCommitRename(c, v)} onCancel={p.onCancelRename} />
        ) : (
          <h3 title={title}>{title}</h3>
        )}
        <button type="button" className={`icon-btn star${c.favorite ? " on" : ""}`} disabled={c.missing}
          aria-pressed={c.favorite} aria-label={c.favorite ? "Remove from favorites" : "Add to favorites"}
          title={c.favorite ? "Remove from favorites" : "Add to favorites"}
          onClick={() => a.toggleFavorite(c)}>★</button>
        <button type="button" className="icon-btn" aria-label="Close details" title="Close" onClick={p.onClose}>×</button>
      </div>

      <div className="player">
        {c.missing ? (
          <div className="player-msg">File missing</div>
        ) : videoFailed ? (
          <div className="player-msg">
            {c.thumbnail && <img src={convertFileSrc(c.thumbnail)} alt="" />}
            <span>Preview unavailable. Open in your player.</span>
            <button type="button" className="btn btn-sm" onClick={() => a.open(c)}>Open</button>
          </div>
        ) : (
          <video
            ref={setVideo}
            src={src}
            poster={c.thumbnail ? convertFileSrc(c.thumbnail) : undefined}
            controls
            preload="metadata"
            playsInline
            disablePictureInPicture
            onLoadedMetadata={e => { const d = e.currentTarget.duration; if (Number.isFinite(d)) setVideoDur(d); }}
            onTimeUpdate={e => setPlayhead(e.currentTarget.currentTime)}
            onPlay={p.onPlay}
            // Releasing the file (src cleared before rename/delete) also fires
            // an error; only a failure of the real source counts.
            onError={e => { if (src && e.currentTarget.getAttribute("src") === src) setVideoFailed(true); }}
          />
        )}
      </div>

      {!c.missing && (
        <div className="trim">
          <TrimBar duration={duration} start={start} end={end} playhead={playhead}
            onChange={(s, e) => { setStart(s); setEnd(e); }} onSeek={seek} />
          <div className="times">
            <span>0:00</span>
            <span>{duration < MIN_TRIM_SECS ? "too short to trim" : trimmed ? `trim ${formatClock(start)} – ${formatClock(end)}` : "drag the handles to trim"}</span>
            <span>{formatClock(duration)}</span>
          </div>
        </div>
      )}

      <dl className="facts">
        <dt>Saved</dt><dd>{saved}</dd>
        <dt>Length</dt><dd>{formatClock(duration)}{c.fps > 0 ? ` · ${Math.round(c.fps)} fps` : ""}</dd>
        <dt>Size</dt><dd>{formatBytes(c.filesize_b)}{c.width > 0 ? ` · ${c.width}×${c.height}` : ""}</dd>
        <dt>Source</dt><dd>{appName(c)}</dd>
        <dt>File</dt><dd className="file" title={c.filepath}>{c.filename}</dd>
      </dl>

      {!c.missing && <TagEditor tags={tags} onChange={next => void p.onTagsChange(c, next)} />}

      {c.missing ? (
        <div className="actions">
          <button type="button" className="btn danger wide" onClick={() => a.removeFromLibrary(c)}>Remove from library</button>
        </div>
      ) : (
        <div className="actions">
          <button type="button" className="btn" onClick={() => a.reveal(c)} title="Reveal in Explorer (Ctrl+E)">Reveal</button>
          <DropdownMenu.Root>
            <DropdownMenu.Trigger asChild>
              <button type="button" className="btn" disabled={!canExport}
                title={trimmed ? `Export ${formatClock(start)} – ${formatClock(end)}` : "Export the whole clip"}>
                {exporting ? "Exporting…" : "Export…"}
              </button>
            </DropdownMenu.Trigger>
            <DropdownMenu.Portal>
              <DropdownMenu.Content className="menu" align="end" sideOffset={4} collisionPadding={8}>
                <DropdownMenu.Label className="menu-label">
                  {trimmed ? `Export ${formatClock(start)} – ${formatClock(end)} as` : "Export whole clip as"}
                </DropdownMenu.Label>
                {EXPORT_FORMATS.map(f => (
                  <DropdownMenu.Item key={f.value} className="menu-item" onSelect={() => void doExport(f.value)}>
                    {f.label}<span className="menu-keys">.{f.ext}</span>
                  </DropdownMenu.Item>
                ))}
              </DropdownMenu.Content>
            </DropdownMenu.Portal>
          </DropdownMenu.Root>
          <button type="button" className="btn" onClick={() => a.copy(c)} title="Copy file (Ctrl+C)">Copy</button>
          <button type="button" className="btn" onClick={() => a.rename(c, "panel")} title="Rename (F2)">Rename</button>
          <button type="button" className="btn ghost-danger wide" onClick={() => a.askDelete(c)}>Delete…</button>
        </div>
      )}
    </aside>
  );
}
