import { useRef } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { open as openUrl } from "@tauri-apps/plugin-shell";
import { PRIVACY_URL } from "../diagnostics";

interface Props {
  open: boolean;
  /** true = Turn on; false = Not now (also on close or Esc). */
  onAnswer: (on: boolean) => void;
}

/** Diagnostics consent, shown when the user never answered or said yes under an older privacy policy. */
export function ConsentModal({ open, onAnswer }: Props) {
  // Initial focus on Not now: Enter must never turn diagnostics on by accident.
  const notNow = useRef<HTMLButtonElement>(null);
  return (
    <Dialog.Root open={open} onOpenChange={o => { if (!o) onAnswer(false); }}>
      <Dialog.Portal>
        <Dialog.Overlay className="sheet-overlay confirm-overlay" />
        <Dialog.Content className="confirm consent"
          onOpenAutoFocus={e => { e.preventDefault(); notNow.current?.focus(); }}>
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
              <p>
                Reports are processed by Google Cloud and Neon (hosting, storage and database), and, only when a report is used to fix
                a bug, by Fuel iX and its model provider Anthropic. GitHub Actions runners receive scrubbed report contents during a fix run, and public issues show only aggregate summaries. The privacy notice has details.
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
            <button type="button" className="btn" ref={notNow} onClick={() => onAnswer(false)}>Not now</button>
            <button type="button" className="btn btn-primary" onClick={() => onAnswer(true)}>Turn on</button>
          </div>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
