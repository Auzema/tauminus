// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

type ToastKind = "info" | "ok" | "error";

export interface ToastOptions {
  kind?: ToastKind;
  /** One action, such as Undo or Retry. */
  action?: { label: string; run: () => void };
  /** Milliseconds before it goes away. An error stays until dismissed unless this is set. */
  duration?: number;
}

export type ToastListener = (message: string, options?: ToastOptions) => void;

export interface ToastNotice extends ToastOptions {
  message: string;
}

/** Make room for the latest message without dismissing a persistent error.
 * Apply the same rule before the UI mounts and while it is visible. */
export function enqueueToast<T extends ToastNotice>(items: readonly T[], next: T): T[] {
  const queue = [...items, next];
  if (items.length >= 4) {
    const expired = items.findIndex((item) => item.kind !== "error" || item.duration !== undefined);
    if (expired >= 0) queue.splice(expired, 1);
  }
  return queue;
}
