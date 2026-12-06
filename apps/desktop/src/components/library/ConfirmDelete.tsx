/** In-app delete confirmation (Radix Dialog; never window.confirm). */
import * as Dialog from "@radix-ui/react-dialog";
import type { RemoveMode } from "../../types";

interface Props {
  /** Title of the clip being deleted, or null when closed. */
  title: string | null;
  /** The file is already gone: only "Remove from library" is offered. */
  missing: boolean;
  busy: boolean;
  onChoose(mode: RemoveMode): void;
  onCancel(): void;
  /** Where focus goes on close (Radix would return it to the trigger). */
  onCloseAutoFocus(e: Event): void;
}

export function ConfirmDelete({ title, missing, busy, onChoose, onCancel, onCloseAutoFocus }: Props) {
  return (
    <Dialog.Root open={title !== null} onOpenChange={o => { if (!o && !busy) onCancel(); }}>
      <Dialog.Portal>
        <Dialog.Overlay className="sheet-overlay confirm-overlay" />
        <Dialog.Content className="confirm" role="alertdialog" onCloseAutoFocus={onCloseAutoFocus}>
          <Dialog.Title className="confirm-title">Delete “{title}”?</Dialog.Title>
          <Dialog.Description className="confirm-text">
            {missing
              ? "The file is already gone. This removes the clip from your library."
              : "Remove it from the library and keep the file, or move the file to the Recycle Bin, where you can restore it."}
          </Dialog.Description>
          <div className="confirm-actions">
            <Dialog.Close className="btn" disabled={busy}>Cancel</Dialog.Close>
            <button type="button" className={`btn${missing ? " danger" : ""}`} disabled={busy}
              onClick={() => onChoose("library")}>Remove from library</button>
            {!missing && (
              <button type="button" className="btn danger" disabled={busy}
                onClick={() => onChoose("recycle")}>Move to Recycle Bin</button>
            )}
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
