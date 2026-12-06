/** The library: sidebar filters, search and sort, the clip grid and the
 *  detail panel. Owns the clip list, selection, previews and clip actions. */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import {
  copyFilesToClipboard, exportClip, getClips, openPath, removeClip, renameClip, revealInExplorer,
  setFavorite, storageSummary, updateClipTags,
} from "../api";
import type { Clip, ExportFormat, FolderUsage, RemoveMode } from "../types";
import {
  counts as countClips, displayTitle, filterClips, groupByDay, isSameLocalDay, mergeClips, sortClips,
  type DayGroup, type SortKey,
} from "../library";
import { formatClock } from "../format";
import { splitDisplay } from "../hotkeys";
import { useToast } from "./Toasts";
import { useSaveShortcut } from "./TopBar";
import { Sidebar, type SidebarSelection } from "./library/Sidebar";
import { ClipGrid } from "./library/ClipGrid";
import type { CardHandlers } from "./library/ClipCard";
import type { ClipActions } from "./library/ClipMenu";
import { DetailPanel } from "./library/DetailPanel";
import { ConfirmDelete } from "./library/ConfirmDelete";
import { focusCard, releaseVideo } from "./library/media";

interface Props {
  /** Bound shortcuts (for the empty-library hint). */
  hotkeys: Record<string, string>;
  /** Configured replay buffer length in seconds (0 = off). */
  bufferSecs: number;
}

const SORTS: { key: SortKey; label: string }[] = [
  { key: "newest", label: "Newest" },
  { key: "longest", label: "Longest" },
  { key: "largest", label: "Largest" },
];

/** Events after which the clip list may have changed. "library-changed"
 *  follows "replay-saved" once the new row (and thumbnail) exist. */
const REFRESH_EVENTS = ["replay-saved", "recording-finished", "library-changed"];

/** Typing targets and controls keep their own keys; a modal owns the keyboard. */
const OWN_KEYS = "input, textarea, select, button, a, video, [role=slider], [role=menu], [role=menuitem], [contenteditable=true]";

function Keys({ display }: { display: string }) {
  return (
    <span className="keycaps">
      {splitDisplay(display).map((k, i) => <kbd key={i} className="keycap">{k}</kbd>)}
    </span>
  );
}

function EmptyLibrary({ shortcut, bufferSecs }: { shortcut: string; bufferSecs: number }) {
  return (
    <div className="lib-empty">
      <div className="lib-empty-art" aria-hidden><span /><span /><span /></div>
      <h2>Your clips will show up here.</h2>
      {shortcut && bufferSecs > 0 ? (
        <p>Press <Keys display={shortcut} /> to save the last <span className="mono">{formatClock(bufferSecs)}</span>.</p>
      ) : shortcut ? (
        <p>Choose a replay buffer length in Settings, then press <Keys display={shortcut} /> to save a clip.</p>
      ) : (
        <p>Turn on the replay buffer and use <b>Save clip</b> in the top bar, or start a recording.</p>
      )}
    </div>
  );
}

export function LibraryView({ hotkeys, bufferSecs }: Props) {
  const { toast } = useToast();
  const shortcut = useSaveShortcut(hotkeys);

  const [clips, setClips] = useState<Clip[]>([]);
  const [storage, setStorage] = useState<FolderUsage[]>([]);
  const [loaded, setLoaded] = useState(false);
  const [now, setNow] = useState(() => new Date());

  const [nav, setNav] = useState<SidebarSelection>({ view: "all" });
  const [query, setQuery] = useState("");
  const [sort, setSort] = useState<SortKey>("newest");

  const [selectedId, setSelectedId] = useState<number | null>(null);
  const [previewId, setPreviewId] = useState<number | null>(null);
  const [renaming, setRenaming] = useState<{ id: number; where: "card" | "panel" } | null>(null);
  const renamingRef = useRef(renaming); renamingRef.current = renaming;
  const [deleting, setDeleting] = useState<Clip | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);
  /** A clip whose file is being renamed or deleted: no `<video>` may hold it. */
  const [suspendedId, setSuspendedId] = useState<number | null>(null);

  const panelVideo = useRef<HTMLVideoElement | null>(null);
  const previewVideo = useRef<HTMLVideoElement | null>(null);
  const previewIdRef = useRef(previewId); previewIdRef.current = previewId;
  const selectedIdRef = useRef(selectedId); selectedIdRef.current = selectedId;

  // ── Loading ───────────────────────────────────────────────────────────────
  const seq = useRef(0);
  const refresh = useCallback(async () => {
    const n = ++seq.current;
    const [c, s] = await Promise.allSettled([getClips(), storageSummary()]);
    if (n !== seq.current) return; // a newer refresh started; its answer wins
    if (c.status === "fulfilled") {
      setClips(prev => mergeClips(prev, c.value));
      // Only a new local day changes labels; keeping `now` stable lets cards skip rendering.
      const t = new Date();
      setNow(prev => (isSameLocalDay(prev, t) ? prev : t));
    }
    else toast({ title: "Couldn't load the library", detail: String(c.reason), kind: "error" });
    if (s.status === "fulfilled") setStorage(s.value);
    setLoaded(true);
  }, [toast]);

  useEffect(() => {
    void refresh();
    const onFocus = () => void refresh();
    const onVisible = () => { if (document.visibilityState === "visible") void refresh(); };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisible);
    const unlisten = REFRESH_EVENTS.map(ev => listen(ev, () => void refresh()));
    return () => {
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisible);
      unlisten.forEach(u => u.then(f => f()));
    };
  }, [refresh]);

  /** An optimistic local change: answers of refreshes already in flight are stale. */
  const invalidate = () => { seq.current++; };

  // ── Derived ───────────────────────────────────────────────────────────────
  const byId = useMemo(() => new Map(clips.map(c => [c.id, c])), [clips]);
  const selected = selectedId !== null ? byId.get(selectedId) ?? null : null;
  const totals = useMemo(() => countClips(clips), [clips]);
  const visible = useMemo(() => sortClips(filterClips(clips, { ...nav, query }), sort), [clips, nav, query, sort]);
  const visibleRef = useRef(visible); visibleRef.current = visible;
  const navRef = useRef(nav); navRef.current = nav;
  const queryRef = useRef(query); queryRef.current = query;
  const groups: DayGroup[] = useMemo(
    () => (sort === "newest" ? groupByDay(visible, now) : [{ label: "", clips: visible }]),
    [visible, sort, now],
  );

  // A clip that left the list (deleted elsewhere) can't stay selected.
  useEffect(() => {
    if (loaded && selectedId !== null && !byId.has(selectedId)) setSelectedId(null);
  }, [loaded, selectedId, byId]);

  // ── Videos: at most one plays, and none holds a file being changed ────────
  const stopPreview = useCallback((id: number) => {
    if (previewIdRef.current !== id) return;
    releaseVideo(previewVideo.current);
    setPreviewId(null);
  }, []);
  const startPreview = useCallback((id: number) => {
    panelVideo.current?.pause();
    setPreviewId(id);
  }, []);
  const release = (id: number) => {
    setSuspendedId(id);
    if (previewIdRef.current === id) { releaseVideo(previewVideo.current); setPreviewId(null); }
    if (selectedIdRef.current === id) releaseVideo(panelVideo.current);
  };

  // ── Actions ───────────────────────────────────────────────────────────────
  const fail = (title: string) => (e: unknown) => toast({ title, detail: String(e), kind: "error" });

  const commitRename = async (c: Clip, title: string) => {
    setRenaming(null);
    release(c.id);
    try {
      const updated = await renameClip(c.id, title);
      invalidate();
      setClips(cs => cs.map(x => (x.id === updated.id ? updated : x)));
      toast({ title: "Renamed", detail: updated.filename, kind: "success" });
    } catch (e) {
      fail("Couldn't rename the clip")(e);
    } finally {
      setSuspendedId(null);
      focusCard(c.id, true);
      void refresh();
    }
  };

  /** Where focus goes when the delete dialog closes. */
  const focusAfterDelete = useRef<number | null>(null);
  const remove = async (c: Clip, mode: RemoveMode) => {
    setDeleteBusy(true);
    release(c.id);
    // The next card (or the previous one, if this was the last) takes over.
    const i = visibleRef.current.findIndex(x => x.id === c.id);
    const neighbour = i < 0 ? undefined : visibleRef.current[i + 1] ?? visibleRef.current[i - 1];
    try {
      await removeClip(c.id, mode);
      invalidate();
      setClips(cs => cs.filter(x => x.id !== c.id));
      if (selectedIdRef.current === c.id) {
        // The selected clip went: the next one takes over the selection.
        setSelectedId(neighbour?.id ?? null);
      }
      // Focus moves to where the deleted card was; the selection is otherwise kept.
      focusAfterDelete.current = neighbour?.id ?? selectedIdRef.current;
      if (focusAfterDelete.current !== null && focusAfterDelete.current !== c.id) focusCard(focusAfterDelete.current);
      else focusAfterDelete.current = null;
      toast({
        title: mode === "recycle" ? "Moved to the Recycle Bin" : "Removed from library",
        detail: displayTitle(c, new Date()),
        kind: "success",
      });
    } catch (e) {
      fail(mode === "recycle" ? "Couldn't delete the clip" : "Couldn't remove the clip")(e);
    } finally {
      setDeleteBusy(false);
      setDeleting(null);
      setSuspendedId(null);
      void refresh();
    }
  };

  const actions: ClipActions = {
    reveal: c => { revealInExplorer(c.filepath).catch(fail("Couldn't open Explorer")); },
    open: c => { openPath(c.filepath).catch(fail("Couldn't open the clip")); },
    copy: c => {
      copyFilesToClipboard([c.filepath])
        .then(() => toast({ title: "File copied", detail: "Paste it into Discord or Explorer.", kind: "success" }))
        .catch(fail("Couldn't copy the file"));
    },
    copyPath: c => {
      navigator.clipboard.writeText(c.filepath)
        .then(() => toast({ title: "Path copied", kind: "info" }))
        .catch(fail("Couldn't copy the path"));
    },
    rename: (c, where = "card") => {
      if (c.missing) return;
      if (where === "panel") setSelectedId(c.id);
      setRenaming({ id: c.id, where });
    },
    trim: c => setSelectedId(c.id),
    toggleFavorite: c => {
      const fav = !c.favorite;
      invalidate();
      setClips(cs => cs.map(x => (x.id === c.id ? { ...x, favorite: fav } : x)));
      setFavorite(c.id, fav)
        .catch(fail("Couldn't update favorites"))
        .finally(() => void refresh());
    },
    askDelete: c => { focusAfterDelete.current = c.id; setDeleting(c); },
    removeFromLibrary: c => void remove(c, "library"),
  };

  const onExport = async (c: Clip, start: number, end: number, format: ExportFormat) => {
    try {
      const out = await exportClip(c.id, start, end, format);
      invalidate();
      setClips(cs => [out, ...cs.filter(x => x.id !== out.id)]);
      // Show the new clip, even if the current filter would hide it.
      if (filterClips([out], { ...navRef.current, query: queryRef.current }).length === 0) {
        setNav({ view: "all" });
        setQuery("");
      }
      setSelectedId(out.id);
      focusCard(out.id);
      toast({ title: "Exported", detail: out.title ?? out.filename, kind: "success" });
    } catch (e) {
      fail("Export failed")(e);
    } finally {
      void refresh();
    }
  };

  const onTagsChange = async (c: Clip, tags: string[]) => {
    const joined = tags.join(", ");
    invalidate();
    setClips(cs => cs.map(x => (x.id === c.id ? { ...x, tags: joined } : x)));
    try { await updateClipTags(c.id, joined); }
    catch (e) { fail("Couldn't save the tags")(e); }
    finally { void refresh(); }
  };

  // Cards are memoized: hand them one stable object that calls the latest code.
  const latest = useRef({ actions, commitRename, closePanel: () => {} });
  latest.current = { actions, commitRename, closePanel: () => closePanel() };
  const handlers: CardHandlers = useMemo(() => ({
    select: c => setSelectedId(c.id),
    open: c => latest.current.actions.open(c),
    startPreview,
    stopPreview,
    previewRef: el => {
      if (el) { previewVideo.current = el; return; }
      // The preview video unmounted (card filtered out, list refreshed, error):
      // release its file, and forget it unless another card already took over.
      const old = previewVideo.current;
      previewVideo.current = null;
      if (!old) return;
      releaseVideo(old);
      if (Number(old.dataset.previewId) === previewIdRef.current) setPreviewId(null);
    },
    commitRename: (c, t) => void latest.current.commitRename(c, t),
    cancelRename: () => {
      const r = renamingRef.current;
      setRenaming(null);
      if (r) focusCard(r.id, true);
    },
  }), [startPreview, stopPreview]);

  // ── Keyboard: the focused card, else the selected clip ────────────────────
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented || e.repeat) return;
      const t = e.target instanceof Element ? e.target : null;
      if (t?.closest(OWN_KEYS)) return;
      if (document.querySelector("[role=dialog], [role=alertdialog], [role=menu]")) return;
      const card = t?.closest<HTMLElement>("[data-clip-id]") ?? null;
      const clip = card ? byId.get(Number(card.dataset.clipId)) ?? null : selected;
      if (!clip) return;
      const a = latest.current.actions;
      const plain = !e.ctrlKey && !e.altKey && !e.metaKey;
      const ctrl = e.ctrlKey && !e.altKey && !e.metaKey && !e.shiftKey;
      const k = e.key.toLowerCase();
      if (plain && e.key === "Escape") {
        // In fullscreen, leave Esc to the browser so it exits fullscreen.
        if (document.fullscreenElement || selectedIdRef.current === null) return;
        latest.current.closePanel();
      }
      else if (plain && e.key === " " && card) setSelectedId(clip.id);
      else if (plain && e.key === "Delete") a.askDelete(clip);
      else if (clip.missing) return; // only "Remove from library" applies
      else if (plain && e.key === "Enter") a.open(clip);
      else if (ctrl && k === "e") a.reveal(clip);
      else if (ctrl && k === "c") {
        if (window.getSelection()?.toString()) return; // copying selected text
        a.copy(clip);
      }
      else if (plain && e.key === "F2") a.rename(clip, card ? "card" : "panel");
      else return;
      e.preventDefault();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [byId, selected]);

  const closePanel = () => {
    const id = selectedIdRef.current;
    setSelectedId(null);
    if (renaming?.where === "panel") setRenaming(null);
    if (id !== null) focusCard(id);
  };
  const filtered = nav.view !== "all" || nav.app !== undefined || nav.folder !== undefined || query.trim() !== "";

  return (
    <div className={`library${selected ? " has-detail" : ""}`}>
      <Sidebar counts={totals} storage={storage} selection={nav} onSelect={setNav} />

      <section className="lib" aria-label="Clips">
        <div className="toolbar">
          <label className="search">
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2"
              strokeLinecap="round" aria-hidden><circle cx="11" cy="11" r="7" /><path d="m20 20-3.5-3.5" /></svg>
            <input type="search" placeholder="Search clips, tags, apps…" aria-label="Search clips"
              value={query} onChange={e => setQuery(e.target.value)}
              onKeyDown={e => { if (e.key === "Escape" && query) { e.preventDefault(); setQuery(""); } }} />
          </label>
          <div className="chips" role="radiogroup" aria-label="Sort">
            {SORTS.map(s => (
              <button key={s.key} type="button" role="radio" aria-checked={sort === s.key}
                className={`chip${sort === s.key ? " on" : ""}`} onClick={() => setSort(s.key)}>{s.label}</button>
            ))}
          </div>
        </div>

        <div className="lib-scroll">
          {!loaded ? null : clips.length === 0 ? (
            <EmptyLibrary shortcut={shortcut} bufferSecs={bufferSecs} />
          ) : visible.length === 0 ? (
            <div className="lib-empty small">
              <h2>No clips match.</h2>
              {filtered && (
                <button type="button" className="btn btn-sm" onClick={() => { setNav({ view: "all" }); setQuery(""); }}>
                  Show all clips
                </button>
              )}
            </div>
          ) : (
            <ClipGrid
              groups={groups}
              now={now}
              selectedId={selectedId}
              previewId={previewId}
              renamingId={renaming?.where === "card" ? renaming.id : null}
              handlers={handlers}
              actions={actions}
              byId={byId}
            />
          )}
        </div>
      </section>

      {selected && <div className="detail-scrim" onClick={closePanel} aria-hidden />}
      {selected && (
        <DetailPanel
          key={selected.id}
          clip={selected}
          now={now}
          actions={actions}
          renaming={renaming?.where === "panel" && renaming.id === selected.id}
          onCommitRename={(c, t) => void commitRename(c, t)}
          onCancelRename={handlers.cancelRename}
          videoRef={panelVideo}
          suspended={suspendedId === selected.id}
          onPlay={() => { if (previewIdRef.current !== null) stopPreview(previewIdRef.current); }}
          onClose={closePanel}
          onExport={onExport}
          onTagsChange={onTagsChange}
        />
      )}

      <ConfirmDelete
        title={deleting ? displayTitle(deleting, now) : null}
        missing={deleting?.missing ?? false}
        busy={deleteBusy}
        onChoose={mode => { if (deleting) void remove(deleting, mode); }}
        onCancel={() => setDeleting(null)}
        onCloseAutoFocus={e => {
          e.preventDefault(); // Radix would refocus a menu or button that may be gone
          if (focusAfterDelete.current !== null) focusCard(focusAfterDelete.current);
        }}
      />
    </div>
  );
}
