// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The current workspace in memory for tests and the `e2e` build. It keeps
// the backend's bounds (64 panes, 16 per tab, unique tab ids, a selection
// names a tab of its own project) and holds what was saved last. The `e2e`
// build keeps it in session storage, so a reload restores the tabs as the
// app does. The legacy import only counts what it is given: the real parser
// and its tests live in the backend.

import { SessionCommandError } from "./sessions.ts";
import type {
  LegacyImportView,
  LoadedWorkspaceView,
  PaneTreeSpec,
  WorkspaceSpec,
  WorkspacesClient,
} from "./workspaces.ts";

const MAX_PANES = 64;
const MAX_PANES_PER_TAB = 16;
const KEY = "tauminus.e2e.workspace";

export interface FakeWorkspaceOptions {
  /** Keeps the workspace across reloads; absent keeps it in memory only. */
  storage?: Storage;
  /** Saved hosts that no longer exist. */
  missingHosts?: () => readonly string[];
}

export interface FakeWorkspace extends WorkspacesClient {
  /** How many saves the client took, for tests. */
  readonly saves: number;
  /** The last workspace saved, for tests. */
  readonly saved: WorkspaceSpec | undefined;
  /** Closes the window as the backend does: drains the view first. */
  close(): Promise<void>;
  /**
   * Holds the saves that start from now on until the returned function is
   * called, as a slow backend would.
   */
  holdSaves(): () => void;
}

function panes(tree: PaneTreeSpec): number {
  return tree.kind === "pane" ? 1 : tree.children.reduce((sum, c) => sum + panes(c), 0);
}

function hosts(tree: PaneTreeSpec, into: Set<string>): Set<string> {
  if (tree.kind === "split") {
    for (const child of tree.children) hosts(child, into);
  } else if (tree.launch.kind === "host") {
    into.add(tree.launch.hostId);
  }
  return into;
}

function invalid(message: string): SessionCommandError {
  return new SessionCommandError({ code: "invalid_argument", message });
}

function check(workspace: WorkspaceSpec): void {
  const ids = new Set<string>();
  let total = 0;
  for (const tab of workspace.tabs) {
    if (ids.has(tab.id)) throw invalid("tab id: it is used twice");
    ids.add(tab.id);
    const count = panes(tab.tree);
    if (count > MAX_PANES_PER_TAB) {
      throw new SessionCommandError({ code: "limit_reached", message: "panes in a tab" });
    }
    total += count;
  }
  if (total > MAX_PANES) {
    throw new SessionCommandError({ code: "limit_reached", message: "panes" });
  }
  const projects = new Set<string>();
  for (const selection of workspace.selections ?? []) {
    const tab = workspace.tabs.find((t) => t.id === selection.tabId);
    if (projects.has(selection.projectId) || tab?.projectId !== selection.projectId) {
      throw invalid("selection: it names a tab of another project");
    }
    projects.add(selection.projectId);
  }
}

export function fakeWorkspace(options: FakeWorkspaceOptions = {}): FakeWorkspace {
  let saved: WorkspaceSpec | undefined;
  try {
    const kept = options.storage?.getItem(KEY);
    // A test fake: what it wrote itself is taken as it is.
    const parsed: WorkspaceSpec | null = kept ? JSON.parse(kept) : null;
    saved = parsed ?? undefined;
  } catch {
    saved = undefined;
  }
  let saves = 0;
  let drain: (() => Promise<void>) | undefined;
  let held: Promise<void> | undefined;
  return {
    holdSaves() {
      const release: { done?: () => void } = {};
      const promise = new Promise<void>((done) => {
        release.done = done;
      });
      held = promise;
      return () => {
        if (held === promise) held = undefined;
        release.done?.();
      };
    },
    async onClose(handler) {
      drain = handler;
    },
    async close() {
      await drain?.();
    },
    get saves() {
      return saves;
    },
    get saved() {
      return saved;
    },
    async load(): Promise<LoadedWorkspaceView> {
      const workspace = structuredClone(saved ?? { tabs: [], activeTab: null, selections: [] });
      const named = new Set<string>();
      for (const tab of workspace.tabs) hosts(tab.tree, named);
      const gone = new Set(options.missingHosts?.() ?? []);
      return {
        workspace,
        missingHosts: [...named].filter((h) => gone.has(h)),
        unreadableTabs: [],
      };
    },
    async save(workspace) {
      check(workspace);
      if (held) await held;
      saves += 1;
      saved = structuredClone(workspace);
      try {
        options.storage?.setItem(KEY, JSON.stringify(saved));
      } catch {
        // A full storage keeps the copy in memory.
      }
    },
    async importLegacy(raw): Promise<LegacyImportView> {
      let names: string[];
      try {
        const parsed: unknown = JSON.parse(raw);
        if (!Array.isArray(parsed)) throw new Error("not a list");
        names = parsed.map((w: unknown, i) =>
          typeof w === "object" && w !== null && "name" in w && typeof w.name === "string"
            ? w.name
            : `Workspace ${i + 1}`,
        );
      } catch (error) {
        return {
          deleteKey: false,
          imported: [],
          skipped: [],
          converted: [],
          kept: `the saved workspaces could not be read: ${String(error)}`,
        };
      }
      return { deleteKey: true, imported: names, skipped: [], converted: [], kept: null };
    },
  };
}
