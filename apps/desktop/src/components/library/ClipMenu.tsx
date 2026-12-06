/** Clip actions: one set of handlers, used by the right-click menu, the
 *  detail panel buttons and the keyboard shortcuts. */
import * as ContextMenu from "@radix-ui/react-context-menu";
import type { Clip } from "../../types";

export interface ClipActions {
  reveal(c: Clip): void;
  open(c: Clip): void;
  copy(c: Clip): void;
  copyPath(c: Clip): void;
  /** Starts inline rename on the card (`"card"`) or in the panel. */
  rename(c: Clip, where?: "card" | "panel"): void;
  /** Selects the clip so the detail panel (player, trim, export) shows it. */
  trim(c: Clip): void;
  toggleFavorite(c: Clip): void;
  /** Opens the in-app delete confirmation. */
  askDelete(c: Clip): void;
  /** Removes the row only (used directly for missing files). */
  removeFromLibrary(c: Clip): void;
}

function Item({ label, keys, onSelect, disabled, danger }: {
  label: string; keys?: string; onSelect: () => void; disabled?: boolean; danger?: boolean;
}) {
  return (
    <ContextMenu.Item className={`menu-item${danger ? " danger" : ""}`} disabled={disabled} onSelect={onSelect}>
      {label}
      {keys && <span className="menu-keys">{keys}</span>}
    </ContextMenu.Item>
  );
}

/** The right-click menu items for one clip. A missing file only offers "Remove from library". */
export function ClipMenuItems({ clip: c, actions: a }: { clip: Clip; actions: ClipActions }) {
  const off = c.missing;
  return (
    <>
      {off && <ContextMenu.Label className="menu-label">File missing</ContextMenu.Label>}
      <Item label="Reveal in Explorer" keys="Ctrl+E" disabled={off} onSelect={() => a.reveal(c)} />
      <Item label="Open with default player" keys="Enter" disabled={off} onSelect={() => a.open(c)} />
      <Item label="Copy file" keys="Ctrl+C" disabled={off} onSelect={() => a.copy(c)} />
      <Item label="Copy path" disabled={off} onSelect={() => a.copyPath(c)} />
      <Item label="Rename" keys="F2" disabled={off} onSelect={() => a.rename(c, "card")} />
      <Item label="Trim or export…" disabled={off} onSelect={() => a.trim(c)} />
      <Item label={c.favorite ? "Remove from favorites" : "Add to favorites"} disabled={off}
        onSelect={() => a.toggleFavorite(c)} />
      <ContextMenu.Separator className="menu-sep" />
      {off
        ? <Item label="Remove from library" danger onSelect={() => a.removeFromLibrary(c)} />
        : <Item label="Delete…" keys="Del" danger onSelect={() => a.askDelete(c)} />}
    </>
  );
}
