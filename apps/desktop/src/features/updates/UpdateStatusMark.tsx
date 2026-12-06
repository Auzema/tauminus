// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useSyncExternalStore } from "react";

import { Download } from "@/design/icons.tsx";

import { type UpdatesStore, updateStatusLabel } from "./updates-store.ts";

export interface UpdateStatusMarkProps {
  store: UpdatesStore;
  onOpenUpdates: () => void;
}

/**
 * Status bar mark shown when an app update is available, downloading, or ready
 * to restart. Clicking it opens Settings to Updates & dependencies.
 */
export function UpdateStatusMark({ store, onOpenUpdates }: UpdateStatusMarkProps) {
  const state = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const label = updateStatusLabel(state);
  if (label === undefined) return null;

  return (
    <button
      type="button"
      data-testid="update-status-mark"
      className="inline-flex items-center gap-1 text-[11px] text-accent underline-offset-2 hover:underline"
      onClick={onOpenUpdates}
    >
      <Download className="size-3 shrink-0" />
      <span>{label}</span>
    </button>
  );
}
