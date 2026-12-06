import { createContext, useCallback, useContext, useMemo, useRef, useState, type ReactNode } from "react";
import * as RToast from "@radix-ui/react-toast";
import { enqueueToast } from "../toastQueue";

export type ToastKind = "info" | "success" | "error";

export interface ToastInput {
  title: string;
  detail?: string;
  kind: ToastKind;
  /** Milliseconds on screen; Infinity keeps it until dismissed. Defaults by kind. */
  duration?: number;
}

interface ToastItem extends ToastInput { id: number; open: boolean }

const DEFAULT_MS: Record<ToastKind, number> = { info: 3000, success: 3500, error: 7000 };
const MAX_VISIBLE = 4;

const ToastContext = createContext<((t: ToastInput) => void) | null>(null);

/** In-app toasts, bottom-right (Radix Toast). */
export function ToastProvider({ children }: { children: ReactNode }) {
  const [items, setItems] = useState<ToastItem[]>([]);
  const nextId = useRef(1);

  const toast = useCallback((t: ToastInput) => {
    const id = nextId.current++;
    setItems(prev => enqueueToast(prev, { ...t, id, open: true }, MAX_VISIBLE));
  }, []);

  const close = (id: number) =>
    setItems(prev => prev.map(i => (i.id === id ? { ...i, open: false } : i)));
  // Drop closed toasts once their exit animation had time to run.
  const remove = (id: number) => window.setTimeout(() => setItems(prev => prev.filter(i => i.id !== id)), 250);

  return (
    <ToastContext.Provider value={toast}>
      <RToast.Provider swipeDirection="right" label="Notifications">
        {children}
        {items.map(t => (
          <RToast.Root
            key={t.id}
            className={`toast toast-${t.kind}`}
            open={t.open}
            duration={t.duration ?? DEFAULT_MS[t.kind]}
            type={t.kind === "error" ? "foreground" : "background"}
            onOpenChange={o => { if (!o) { close(t.id); remove(t.id); } }}
          >
            <span className="toast-mark" aria-hidden />
            <div className="toast-body">
              <RToast.Title className="toast-title">{t.title}</RToast.Title>
              {t.detail && <RToast.Description className="toast-detail">{t.detail}</RToast.Description>}
            </div>
            {t.kind === "error" && (
              <RToast.Action
                className="btn btn-sm"
                altText="Copy the error text"
                onClick={e => {
                  e.preventDefault(); // keep the toast open
                  navigator.clipboard.writeText([t.title, t.detail].filter(Boolean).join(": ")).catch(() => {});
                }}
              >Copy</RToast.Action>
            )}
            <RToast.Close className="toast-close" aria-label="Dismiss">×</RToast.Close>
          </RToast.Root>
        ))}
        <RToast.Viewport className="toast-viewport" />
      </RToast.Provider>
    </ToastContext.Provider>
  );
}

/** `toast({ title, detail?, kind })`. Must be used under `ToastProvider`. */
export function useToast() {
  const toast = useContext(ToastContext);
  if (!toast) throw new Error("useToast must be used inside <ToastProvider>");
  return useMemo(() => ({ toast }), [toast]);
}

/** Adapter for older components that report a one-line status string. */
export function statusToToast(msg: string): ToastInput {
  return { title: msg, kind: /error|failed|cannot|could not|invalid/i.test(msg) ? "error" : "info" };
}
