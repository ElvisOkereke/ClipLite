/** The clip grid, grouped by day, with one shared right-click menu. */
import { useRef, useState, type KeyboardEvent, type MouseEvent } from "react";
import * as ContextMenu from "@radix-ui/react-context-menu";
import type { Clip } from "../../types";
import type { DayGroup } from "../../library";
import { ClipCard, type CardHandlers } from "./ClipCard";
import { ClipMenuItems, type ClipActions } from "./ClipMenu";
import { focusCard } from "./media";

interface Props {
  /** Groups to show; a group with an empty label renders without a heading. */
  groups: DayGroup[];
  now: Date;
  selectedId: number | null;
  previewId: number | null;
  renamingId: number | null;
  handlers: CardHandlers;
  actions: ClipActions;
  /** Clip lookup for the right-click target. */
  byId: Map<number, Clip>;
}

const cardOf = (t: EventTarget | null) =>
  (t instanceof Element ? t.closest<HTMLElement>("[data-clip-id]") : null);

/** Arrow keys move focus (and selection) between cards, like Explorer. */
function moveFocus(e: KeyboardEvent<HTMLDivElement>, byId: Map<number, Clip>, select: (c: Clip) => void) {
  const from = cardOf(e.target);
  if (!from || from !== e.target) return;
  const cards = [...e.currentTarget.querySelectorAll<HTMLElement>("[data-clip-id]")];
  const i = cards.indexOf(from);
  let to: HTMLElement | undefined;
  if (e.key === "ArrowRight") to = cards[i + 1];
  else if (e.key === "ArrowLeft") to = cards[i - 1];
  else if (e.key === "Home") to = cards[0];
  else if (e.key === "End") to = cards[cards.length - 1];
  else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
    // The card in the next/previous row closest to the same column.
    const r = from.getBoundingClientRect();
    const down = e.key === "ArrowDown";
    let best = Infinity;
    for (const c of cards) {
      const cr = c.getBoundingClientRect();
      const dy = down ? cr.top - r.top : r.top - cr.top;
      if (dy < 4) continue;
      const score = dy * 4 + Math.abs(cr.left - r.left);
      if (score < best) { best = score; to = c; }
    }
  } else return;
  e.preventDefault();
  if (!to) return;
  to.focus();
  to.scrollIntoView({ block: "nearest" });
  const clip = byId.get(Number(to.dataset.clipId));
  if (clip) select(clip);
}

export function ClipGrid({ groups, now, selectedId, previewId, renamingId, handlers, actions, byId }: Props) {
  const [menuClip, setMenuClip] = useState<Clip | null>(null);
  const menuClipId = useRef<number | null>(null);
  const renamingRef = useRef(renamingId); renamingRef.current = renamingId;
  // Ungrouped (sorted by length or size): cards show their date.
  const showDate = !groups.some(g => g.label);
  const firstId = groups[0]?.clips[0]?.id ?? null;
  const tabbableId = selectedId !== null && byId.has(selectedId) ? selectedId : firstId;

  const onContextMenu = (e: MouseEvent) => {
    const card = cardOf(e.target);
    const clip = card ? byId.get(Number(card.dataset.clipId)) : undefined;
    if (!clip) { e.preventDefault(); return; } // empty space: no menu (and no WebView menu)
    handlers.stopPreview(clip.id);
    menuClipId.current = clip.id;
    setMenuClip(clip);
  };

  return (
    <ContextMenu.Root onOpenChange={o => { if (!o) setMenuClip(null); }}>
      <ContextMenu.Trigger asChild onContextMenu={onContextMenu}>
        <div className="clip-groups" role="listbox" aria-label="Clips"
          onKeyDown={e => moveFocus(e, byId, handlers.select)}>
          {groups.map(g => (
            <section key={g.label || "all"} className="day-group" role="group" aria-label={g.label || "Clips"}>
              {g.label && <h2 className="day">{g.label}</h2>}
              <div className="grid">
                {g.clips.map(c => (
                  <ClipCard
                    key={c.id}
                    clip={c}
                    now={now}
                    selected={c.id === selectedId}
                    tabbable={c.id === tabbableId}
                    previewing={c.id === previewId}
                    renaming={c.id === renamingId}
                    showDate={showDate}
                    handlers={handlers}
                  />
                ))}
              </div>
            </section>
          ))}
        </div>
      </ContextMenu.Trigger>
      <ContextMenu.Portal>
        <ContextMenu.Content className="menu" collisionPadding={8}
          onCloseAutoFocus={e => {
            // Radix would focus the trigger (the whole grid), which also blurs
            // and cancels a rename just started from the menu. Return focus to
            // the card instead, unless a rename input now owns it.
            e.preventDefault();
            if (renamingRef.current === null && menuClipId.current !== null) focusCard(menuClipId.current);
          }}>
          {menuClip && <ClipMenuItems clip={menuClip} actions={actions} />}
        </ContextMenu.Content>
      </ContextMenu.Portal>
    </ContextMenu.Root>
  );
}
