import { useCallback, useEffect, useState } from "react";
import * as Dialog from "@radix-ui/react-dialog";
import { open as openUrl } from "@tauri-apps/plugin-shell";
import { DebugPanel } from "../DebugPanel";
import { useToast } from "../Toasts";
import {
  confirmSend, deleteMyData, diagnosticsStatus, openReportsFolder, sendReportNow, setDiagnosticsConsent,
} from "../../api";
import { lastSentText, NO_UPLOAD_TEXT, PRIVACY_URL } from "../../diagnostics";
import type { DiagnosticsStatus, Settings } from "../../types";

/** Owned by the diagnostics commands, not the settings draft: the switch and
 *  Delete my data apply at once, and the endpoint is fixed per build. */
export const FIELDS: (keyof Settings)[] = ["diagnostics_consent", "diagnostics_endpoint"];

interface Props {
  /** Consent changed in Rust (switch or Delete my data). */
  onConsentChange: (consent: boolean | null) => void;
}

export function DiagnosticsSection({ onConsentChange }: Props) {
  const { toast } = useToast();
  const [status, setStatus] = useState<DiagnosticsStatus | null>(null);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [preview, setPreview] = useState<string | null>(null);
  const [confirmDelete, setConfirmDelete] = useState(false);
  // Collapsed by default: the panel polls the backend every second while shown.
  const [debugOpen, setDebugOpen] = useState(false);

  const refresh = useCallback(() => { diagnosticsStatus().then(setStatus).catch(console.error); }, []);
  useEffect(refresh, [refresh]);

  const fail = (title: string) => (e: unknown) => toast({ title, detail: String(e), kind: "error" });

  const setConsent = async (on: boolean) => {
    setBusy(true);
    try {
      setStatus(await setDiagnosticsConsent(on));
      onConsentChange(on);
    } catch (e) { fail("Could not change diagnostics")(e); }
    setBusy(false);
  };

  const buildReport = async () => {
    setBusy(true);
    try {
      const { preview_path } = await sendReportNow(note.trim() || null);
      setPreview(preview_path);
    } catch (e) { fail("Could not build the report")(e); }
    setBusy(false);
  };

  const send = async () => {
    if (!preview) return;
    const path = preview;
    setPreview(null);
    try {
      await confirmSend(path);
      setNote("");
      toast({ title: "Report sent", detail: "It uploads in the background.", kind: "success" });
    } catch (e) { fail("Could not send the report")(e); }
    refresh();
  };

  const remove = async () => {
    setConfirmDelete(false);
    setBusy(true);
    try {
      const outcome = await deleteMyData();
      onConsentChange(false);
      toast({
        title: outcome === "queued" ? "Diagnostics turned off" : "Your diagnostics data was deleted",
        detail: outcome === "queued"
          ? "Your data will be deleted as soon as ClipLite can reach the server."
          : outcome === "nothing_to_delete" ? "Nothing had been sent." : undefined,
        kind: "success",
      });
    } catch (e) { fail("Could not delete your data")(e); }
    setBusy(false);
    refresh();
  };

  const on = status?.consent === true;
  const canSend = status?.upload_available ?? false;

  return (
    <section className="settings-section" aria-labelledby="set-diag">
      <h3 id="set-diag">Diagnostics</h3>
      <div className="card">
        <div className="form-row">
          <input id="set-diag-on" type="checkbox" checked={on} disabled={!status || busy}
            onChange={e => setConsent(e.target.checked)} />
          <label htmlFor="set-diag-on">Send diagnostics automatically</label>
        </div>
        <p className="form-hint">
          When something goes wrong, ClipLite sends system info, logs with personal details removed, settings and
          capture health. Never video, screenshots, audio, your name or your PC's name.{" "}
          <a href={PRIVACY_URL} onClick={e => { e.preventDefault(); openUrl(PRIVACY_URL).catch(console.error); }}>
            Privacy notice
          </a>
        </p>
        <p className="form-hint" aria-live="polite">
          {status ? lastSentText(status.last_sent) : " "}
          {status && status.pending > 0 ? ` · ${status.pending} waiting to send` : ""}
        </p>

        <label className="form-label" htmlFor="set-diag-note">Note for the report</label>
        <div className="form-row">
          <input id="set-diag-note" type="text" style={{ flex: 1 }} maxLength={500} value={note}
            placeholder="What happened? (optional)" onChange={e => setNote(e.target.value)} />
          <button type="button" className="btn btn-sm" disabled={busy || !canSend} onClick={buildReport}>
            Send a report now
          </button>
        </div>
        {status && !canSend && <p className="form-hint">{NO_UPLOAD_TEXT}</p>}

        <div className="form-row">
          <button type="button" className="btn btn-sm" onClick={() => openReportsFolder().catch(fail("Could not open the folder"))}>
            Open reports folder
          </button>
          <button type="button" className="btn btn-sm danger" disabled={busy || !status} onClick={() => setConfirmDelete(true)}>
            Delete my data
          </button>
        </div>

        <button type="button" className="btn btn-sm" aria-expanded={debugOpen} aria-controls="diag-body"
          onClick={() => setDebugOpen(o => !o)}>
          {debugOpen ? "Hide hotkey diagnostics" : "Show hotkey diagnostics"}
        </button>
        {debugOpen && <div id="diag-body" style={{ marginTop: 10 }}><DebugPanel /></div>}
      </div>

      <Dialog.Root open={preview !== null} onOpenChange={o => { if (!o) setPreview(null); }}>
        <Dialog.Portal>
          <Dialog.Overlay className="sheet-overlay confirm-overlay" />
          <Dialog.Content className="confirm" role="alertdialog">
            <Dialog.Title className="confirm-title">Send this report?</Dialog.Title>
            <Dialog.Description className="confirm-text">
              The report is open in Explorer so you can look inside first. Nothing has been sent yet.
            </Dialog.Description>
            <div className="confirm-actions">
              <Dialog.Close className="btn">Cancel</Dialog.Close>
              <button type="button" className="btn btn-primary" onClick={send}>Send</button>
            </div>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>

      <Dialog.Root open={confirmDelete} onOpenChange={setConfirmDelete}>
        <Dialog.Portal>
          <Dialog.Overlay className="sheet-overlay confirm-overlay" />
          <Dialog.Content className="confirm" role="alertdialog">
            <Dialog.Title className="confirm-title">Delete your diagnostics data?</Dialog.Title>
            <Dialog.Description className="confirm-text">
              This deletes every report ClipLite sent from this PC, clears reports waiting to send, and turns
              automatic diagnostics off.
            </Dialog.Description>
            <div className="confirm-actions">
              <Dialog.Close className="btn">Cancel</Dialog.Close>
              <button type="button" className="btn danger" onClick={remove}>Delete</button>
            </div>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
    </section>
  );
}
