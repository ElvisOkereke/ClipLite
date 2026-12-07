/** One clip in the grid: thumbnail, type badge, duration, title, facts; a
 *  muted preview while hovered. */
import { memo, useEffect, useRef, useState } from "react";
import { convertFileSrc } from "@tauri-apps/api/core";
import type { Clip, ClipKind } from "../../types";
import { dayLabel, displayTitle } from "../../library";
import { formatBytes, formatClock, formatLocalTime } from "../../format";

/** Hover this long before the preview starts. */
export const PREVIEW_DELAY_MS = 300;

const KIND_LABEL: Record<ClipKind, string> = { replay: "Replay", recording: "Rec", export: "Trim" };

/** Stable callbacks shared by every card (one object, so cards can be memoized). */
export interface CardHandlers {
  select(c: Clip): void;
  open(c: Clip): void;
  startPreview(id: number): void;
  stopPreview(id: number): void;
  /** Receives the preview `<video>` element (one at most, app-wide). */
  previewRef(el: HTMLVideoElement | null): void;
  commitRename(c: Clip, title: string): void;
  cancelRename(): void;
}

interface Props {
  clip: Clip;
  now: Date;
  selected: boolean;
  tabbable: boolean;
  previewing: boolean;
  renaming: boolean;
  /** The grid isn't grouped by day: show the date in the facts. */
  showDate: boolean;
  handlers: CardHandlers;
}

/** The title as an input: Enter saves, Esc cancels, blur saves. */
export function InlineRename({ initial, className, onSave, onCancel }: {
  initial: string; className?: string; onSave(v: string): void; onCancel(): void;
}) {
  const [value, setValue] = useState(initial);
  const done = useRef(false);
  const ref = useRef<HTMLInputElement>(null);
  useEffect(() => { ref.current?.focus(); ref.current?.select(); }, []);
  const finish = (save: boolean) => {
    if (done.current) return;
    done.current = true;
    const v = value.trim();
    if (save && v !== "" && v !== initial) onSave(v);
    else onCancel();
  };
  return (
    <input
      ref={ref}
      type="text"
      className={`rename-input ${className ?? ""}`}
      aria-label="New title"
      value={value}
      maxLength={200}
      onChange={e => setValue(e.target.value)}
      onClick={e => e.stopPropagation()}
      onDoubleClick={e => e.stopPropagation()}
      onKeyDown={e => {
        e.stopPropagation(); // card shortcuts (F2, Del, Ctrl+C…) must not fire while typing
        if (e.key === "Enter") { e.preventDefault(); finish(true); }
        else if (e.key === "Escape") { e.preventDefault(); finish(false); }
      }}
      // Alt-tabbing away mid-rename blurs too; that must not commit.
      onBlur={() => { if (document.hasFocus()) finish(true); }}
    />
  );
}

function ClipCardImpl({ clip: c, now, selected, tabbable, previewing, renaming, showDate, handlers: h }: Props) {
  const [thumbFailed, setThumbFailed] = useState(false);
  const [videoFailed, setVideoFailed] = useState(false);
  const [playing, setPlaying] = useState(false);
  const timer = useRef<number>();
  const bar = useRef<HTMLSpanElement>(null);

  useEffect(() => { setThumbFailed(false); }, [c.thumbnail]);
  useEffect(() => { setVideoFailed(false); }, [c.filepath]);
  useEffect(() => { if (!previewing) setPlaying(false); }, [previewing]);
  useEffect(() => () => window.clearTimeout(timer.current), []);

  const title = displayTitle(c, now);
  const time = formatLocalTime(c.created_at, now);
  const facts = [showDate ? `${dayLabel(c.created_at, now)} ${time}` : time];
  if (c.width > 0 && c.height > 0) facts.push(`${c.width}×${c.height}`);
  if (c.filesize_b > 0) facts.push(formatBytes(c.filesize_b));

  const canPreview = !c.missing && !videoFailed;

  return (
    <div
      className={`clip-card${selected ? " sel" : ""}${c.missing ? " missing" : ""}${playing ? " playing" : ""}`}
      role="option"
      aria-selected={selected}
      aria-label={`${title}, ${KIND_LABEL[c.kind]}, ${formatClock(c.duration_s)}`
        + `${c.favorite ? ", favorite" : ""}${c.missing ? ", file missing" : ""}`}
      tabIndex={tabbable ? 0 : -1}
      data-clip-id={c.id}
      onClick={() => h.select(c)}
      onDoubleClick={() => { if (!c.missing) h.open(c); }}
      onMouseEnter={() => {
        if (!canPreview) return;
        window.clearTimeout(timer.current);
        timer.current = window.setTimeout(() => h.startPreview(c.id), PREVIEW_DELAY_MS);
      }}
      onMouseLeave={() => { window.clearTimeout(timer.current); h.stopPreview(c.id); }}
    >
      <div className="thumb">
        {c.thumbnail && !thumbFailed ? (
          <img src={convertFileSrc(c.thumbnail)} alt="" loading="lazy" decoding="async" draggable={false}
            onError={() => setThumbFailed(true)} />
        ) : (
          <div className="thumb-empty" aria-hidden>
            <svg width="22" height="22" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.6">
              <rect x="3" y="5" width="18" height="14" rx="2" /><path d="m10 9 5 3-5 3z" />
            </svg>
            {c.thumbnail && <small>Preview unavailable</small>}
          </div>
        )}
        {previewing && canPreview && (
          <video
            ref={h.previewRef}
            data-preview-id={c.id}
            src={convertFileSrc(c.filepath)}
            muted loop autoPlay playsInline preload="auto"
            disablePictureInPicture
            onPlaying={() => setPlaying(true)}
            onTimeUpdate={e => {
              const v = e.currentTarget;
              if (bar.current && v.duration > 0) bar.current.style.width = `${(v.currentTime / v.duration) * 100}%`;
            }}
            onError={e => {
              // Clearing src to release the file also fires an error; ignore that one.
              if (e.currentTarget.getAttribute("src") !== convertFileSrc(c.filepath)) return;
              setVideoFailed(true);
              h.stopPreview(c.id);
            }}
          />
        )}
        <span className="kind">{KIND_LABEL[c.kind]}</span>
        {c.favorite && <span className="fav" aria-hidden>★</span>}
        <span className="dur">{formatClock(c.duration_s)}</span>
        {c.missing && <div className="missing-veil">File missing</div>}
        {previewing && canPreview && <span className="progress" ref={bar} />}
      </div>
      <div className="meta">
        {renaming ? (
          <InlineRename initial={title} onSave={v => h.commitRename(c, v)} onCancel={h.cancelRename} />
        ) : (
          <b title={c.filename}>{title}</b>
        )}
        <small>{facts.join(" · ")}</small>
      </div>
    </div>
  );
}

export const ClipCard = memo(ClipCardImpl);
