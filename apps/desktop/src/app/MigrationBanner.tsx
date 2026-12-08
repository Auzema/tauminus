// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useSyncExternalStore } from "react";

import { Icon } from "@/app/icons.tsx";

import type { MigrationNoticeStore } from "./migration-notice-store.ts";

/**
 * One line under the tabs, whether or not the sidebar is open, until the user
 * dismisses it.
 */
export function MigrationBanner({ store }: { store: MigrationNoticeStore }) {
  const text = useSyncExternalStore(store.subscribe, store.getSnapshot);
  if (text === undefined) return null;
  return (
    <output
      aria-label="Settings this version dropped"
      className="mx-2 my-1 flex items-start gap-2 rounded-lg border border-line bg-surface-2 py-1.5 pr-1 pl-2.5 text-xs"
    >
      <span className="flex-1 pt-1">{text}</span>
      <button
        type="button"
        onClick={() => void store.dismiss()}
        aria-label="Dismiss"
        title="Dismiss"
        className="tm-icon-btn size-6 pointer-coarse:size-10"
      >
        <Icon name="x" className="size-3.5" />
      </button>
    </output>
  );
}
