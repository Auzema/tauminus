// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What the editor store reads from the app when it decides whether a save
// runs by itself: the `files.autoSave` setting and whether the host is known.

import type { HostView } from "@/ipc/index.ts";

import type { EditorStoreOptions } from "./editor-store.ts";

/** The parts of the app the policy reads; `Workbench` has them. */
interface PolicySource {
  readonly settings: {
    readonly autoSave: boolean;
    readonly fileSettings?: { wrap: boolean; indent: number | undefined };
    onAppChange(changed: () => void): () => void;
  };
  readonly hosts: {
    getSnapshot(): { readonly view: { readonly hosts: readonly HostView[] } };
    subscribe(changed: () => void): () => void;
  };
}

/**
 * The store's options over `app`. It watches the setting and the host list
 * both, so a document with unsaved text that may save by itself again, such
 * as when auto save is turned on or its host's list loads, starts its wait
 * without another edit.
 */
export function editorPolicy(app: PolicySource): EditorStoreOptions {
  return {
    autoSave: () => app.settings.autoSave,
    display: () => app.settings.fileSettings ?? { wrap: false, indent: undefined },
    hostManual: (hostId) => {
      if (hostId === null) return undefined;
      const host = app.hosts.getSnapshot().view.hosts.find((h) => h.id === hostId);
      return host ? undefined : "The host's policy is not known here, so this file saves by hand.";
    },
    watch: (changed) => {
      const hosts = app.hosts.subscribe(changed);
      const settings = app.settings.onAppChange(changed);
      return () => {
        hosts();
        settings();
      };
    },
  };
}
