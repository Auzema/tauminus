// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type ReactNode,
  createContext,
  use,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
} from "react";

import { Button, IconButton } from "./Button.tsx";
import { cx } from "./cx.ts";
import { Check, Close, WarningCircle } from "./icons.tsx";

import {
  enqueueToast,
  type ToastNotice,
  type ToastListener,
  type ToastOptions,
} from "./toast-queue.ts";

interface Item extends ToastNotice {
  id: number;
}

const TOAST_MS = 5000;
/** Longest message kept; a toast is a glance, not a log. */
export const TOAST_MAX_CHARS = 280;

const ToastContext = createContext<ToastListener>(() => {});

/** Shows a toast: `const toast = useToast(); toast("Copied host name")`. */
export function useToast() {
  return use(ToastContext);
}

function ToastItem({ item, dismiss }: { item: Item; dismiss: (id: number) => void }) {
  const kind = item.kind ?? "info";
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  const paused = hovered || focused;
  const { id, duration } = item;
  // The timer depends on this toast only: pushing or dismissing another one
  // does not restart it. Hover or focus pauses it; leaving starts it over.
  useEffect(() => {
    const ms = duration ?? (kind === "error" ? undefined : TOAST_MS);
    if (ms === undefined || paused) return undefined;
    const timer = setTimeout(() => dismiss(id), ms);
    return () => clearTimeout(timer);
  }, [id, duration, kind, paused, dismiss]);
  const icon = kind === "ok" ? <Check size={14} /> : kind === "error" ? <WarningCircle /> : null;
  return (
    <div
      className={cx("tm-toast", `tm-toast-${kind}`)}
      role={kind === "error" ? "alert" : "status"}
      onPointerEnter={(event) => setHovered(event.pointerType !== "touch")}
      onPointerLeave={() => setHovered(false)}
      onFocus={() => setFocused(true)}
      onBlur={() => setFocused(false)}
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
  const stack = useRef<HTMLDivElement>(null);
  const newest = items.at(-1)?.id;
  useLayoutEffect(() => {
    if (newest === undefined) return;
    const region = stack.current;
    if (region && !region.matches(":focus-within, :hover")) region.scrollTop = region.scrollHeight;
  }, [newest]);
  const push = useCallback((message: string, options: ToastOptions = {}) => {
    next.current += 1;
    const text =
      message.length > TOAST_MAX_CHARS ? `${message.slice(0, TOAST_MAX_CHARS - 1)}…` : message;
    const item: Item = { ...options, id: next.current, message: text };
    setItems((all) => enqueueToast(all, item));
  }, []);
  const dismiss = useCallback((id: number) => {
    setItems((all) => all.filter((x) => x.id !== id));
  }, []);
  return (
    <ToastContext value={push}>
      {children}
      <section className="tm-toasts" aria-label="Notifications">
        <div className="tm-toast-stack" ref={stack}>
          {items.map((item) => (
            <ToastItem key={item.id} item={item} dismiss={dismiss} />
          ))}
        </div>
      </section>
    </ToastContext>
  );
}
