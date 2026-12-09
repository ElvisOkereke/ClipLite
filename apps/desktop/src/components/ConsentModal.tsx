import * as Dialog from "@radix-ui/react-dialog";
import { open as openUrl } from "@tauri-apps/plugin-shell";
import { PRIVACY_URL } from "../diagnostics";

interface Props {
  open: boolean;
  /** true = Turn on; false = Not now (also on close or Esc). */
  onAnswer: (on: boolean) => void;
}

/** One-time diagnostics consent, shown when the user never answered. */
export function ConsentModal({ open, onAnswer }: Props) {
  return (
    <Dialog.Root open={open} onOpenChange={o => { if (!o) onAnswer(false); }}>
      <Dialog.Portal>
        <Dialog.Overlay className="sheet-overlay confirm-overlay" />
        <Dialog.Content className="confirm consent">
          <Dialog.Title className="confirm-title">Help fix problems automatically?</Dialog.Title>
          <Dialog.Description asChild>
            <div className="confirm-text">
              <p>
                When something goes wrong, like dropped frames, a failed save or a crash, ClipLite can send a
                report so it gets fixed.
              </p>
              <p className="consent-label">What's sent</p>
              <p>
                System info (Windows version, CPU, graphics card, displays), logs with personal details
                removed, your ClipLite settings, and capture health. Game and app names are included.
              </p>
              <p className="consent-label">Never sent</p>
              <p>Video, screenshots, audio, your name or your PC's name.</p>
              <p>
                You can turn this off or delete your data any time in Settings → Diagnostics.{" "}
                <a href={PRIVACY_URL} onClick={e => { e.preventDefault(); openUrl(PRIVACY_URL).catch(console.error); }}>
                  Privacy notice
                </a>
              </p>
            </div>
          </Dialog.Description>
          <div className="confirm-actions">
            <button type="button" className="btn" onClick={() => onAnswer(false)}>Not now</button>
            <button type="button" className="btn btn-primary" autoFocus onClick={() => onAnswer(true)}>Turn on</button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
