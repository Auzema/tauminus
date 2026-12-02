// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type ReactNode,
  createContext,
  use,
  useCallback,
  useEffect,
  useRef,
  useState,
} from "react";

import { Button, IconButton } from "./Button.tsx";
import { cx } from "./cx.ts";
import { CheckCircle, Close, Info, WarningCircle } from "./icons.tsx";

export type ToastKind = "info" | "ok" | "error";

export interface ToastOptions {
  kind?: ToastKind;
  /** One action, such as Undo or Retry. */
  action?: { label: string; run: () => void };
  /** Milliseconds before it goes away. An error stays until dismissed unless this is set. */
  duration?: number;
}

interface Item extends ToastOptions {
  id: number;
  message: string;
}

export const TOAST_MS = 5000;
/** Longest message kept; a toast is a glance, not a log. */
export const TOAST_MAX_CHARS = 280;
const MAX_VISIBLE = 4;

const ToastContext = createContext<(message: string, options?: ToastOptions) => void>(() => {});

/** Shows a toast: `const toast = useToast(); toast("Copied host name")`. */
export function useToast() {
  return use(ToastContext);
}

function ToastItem({ item, dismiss }: { item: Item; dismiss: (id: number) => void }) {
  const kind = item.kind ?? "info";
  const [paused, setPaused] = useState(false);
  const { id, duration } = item;
  // The timer depends on this toast only: pushing or dismissing another one
  // does not restart it. Hover or focus pauses it; leaving starts it over.
  useEffect(() => {
    const ms = duration ?? (kind === "error" ? undefined : TOAST_MS);
    if (ms === undefined || paused) return undefined;
    const timer = setTimeout(() => dismiss(id), ms);
    return () => clearTimeout(timer);
  }, [id, duration, kind, paused, dismiss]);
  const icon = kind === "ok" ? <CheckCircle /> : kind === "error" ? <WarningCircle /> : <Info />;
  return (
    <div
      className={cx("tm-toast", `tm-toast-${kind}`)}
      role={kind === "error" ? "alert" : "status"}
      onPointerEnter={() => setPaused(true)}
      onPointerLeave={() => setPaused(false)}
      onFocus={() => setPaused(true)}
      onBlur={() => setPaused(false)}
    >
      {icon}
      <span className="tm-toast-text">{item.message}</span>
      {item.action ? (
        <Button
          size="sm"
          onClick={() => {
            item.action?.run();
            dismiss(id);
          }}
        >
          {item.action.label}
        </Button>
      ) : null}
      <IconButton label="Dismiss" icon={<Close />} size="sm" onClick={() => dismiss(id)} />
    </div>
  );
}

/** Holds the toast list and draws it in a corner. Mount once near the root. */
export function ToastProvider({ children }: { children: ReactNode }) {
  const [items, setItems] = useState<Item[]>([]);
  const next = useRef(0);
  const push = useCallback((message: string, options: ToastOptions = {}) => {
    next.current += 1;
    const text =
      message.length > TOAST_MAX_CHARS ? `${message.slice(0, TOAST_MAX_CHARS - 1)}…` : message;
    const item: Item = { ...options, id: next.current, message: text };
    setItems((all) => [...all, item].slice(-MAX_VISIBLE));
  }, []);
  const dismiss = useCallback((id: number) => {
    setItems((all) => all.filter((x) => x.id !== id));
  }, []);
  return (
    <ToastContext value={push}>
      {children}
      <section className="tm-toasts" aria-label="Notifications">
        {items.map((item) => (
          <ToastItem key={item.id} item={item} dismiss={dismiss} />
        ))}
      </section>
    </ToastContext>
  );
}
