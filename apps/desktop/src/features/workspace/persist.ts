// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The open tabs as the backend keeps them (ADR 0042), and back. A tab is
// kept with its host, project and kind. A pane keeps its explicit name and
// how it was launched: a saved host by id, a serial port by its
// settings, a local shell. A connection typed in by hand is kept as an
// unavailable pane with a fixed label: its endpoint, jump hosts and proxy
// command are never written, so nothing read back can connect anywhere.

import type {
  LegacyImportView,
  PaneLaunchSpec,
  PaneTreeSpec,
  SessionSpec,
  WorkspaceSpec,
  WorkspacesClient,
} from "@/ipc/index.ts";

import type { LayoutNode, PaneId, Template } from "./layout.ts";
import type { NamedSplits } from "./pane-ratios.ts";
import { HOME_PROJECT, type WorkspaceSnapshot } from "./workspace.ts";

/** How a pane was launched, as the backend keeps it. O(1). */
export function launchOf(spec: SessionSpec | undefined, detached = false): PaneLaunchSpec {
  switch (spec?.kind) {
    case undefined:
      return { kind: "local" };
    case "local":
      return { kind: "local", ...(spec.folder !== undefined ? { folder: spec.folder } : {}) };
    case "host":
      return {
        kind: "host",
        hostId: spec.hostId,
        transport: spec.plain ? "plainSsh" : "ssh",
        ...(spec.folder !== undefined ? { folder: spec.folder } : {}),
      };
    case "telnet":
      return { kind: "host", hostId: spec.hostId, transport: "telnet" };
    case "mosh":
      return { kind: "host", hostId: spec.hostId, transport: "mosh" };
    case "runtime":
      return {
        kind: "session",
        hostId: spec.hostId,
        instance: spec.key.instance,
        runtimeId: spec.key.runtimeId,
        witness: spec.witness,
        ...(spec.conversation ? { conversation: spec.conversation } : {}),
        ...(detached ? { detached: true } : {}),
      };
    case "plain-agent":
      if (spec.conversation) {
        return {
          kind: "unavailable",
          label: spec.label,
          reason: spec.exited ? "plainAgentExited" : "plainAgent",
          conversation: spec.conversation,
        };
      }
      return { kind: "unavailable", label: spec.label, reason: "notRestorable" };
    case "runtime-new":
      // Nothing was created yet, and restoring never creates.
      return { kind: "unavailable", label: spec.label, reason: "notRestorable" };
    case "serial":
      return { kind: "serial", port: spec.port };
    case "unavailable":
      return spec.saved;
    default:
      return { kind: "local" };
  }
}

/** The session a pane belongs to, as one text, or `undefined` for any other pane. */
function sessionOf(spec: SessionSpec | undefined): string | undefined {
  return spec?.kind === "runtime"
    ? `${spec.hostId}\u0000${spec.key.instance}\u0000${spec.key.runtimeId}`
    : undefined;
}

/**
 * The tree of panes as kept. The panes that show windows of one session are
 * kept as one, the first, since a restore attaches the key and the host says
 * which windows it has. Every other pane stays where it is, and a split left
 * with one child is that child. O(P).
 */
function treeOf(
  root: LayoutNode,
  launch: (pane: PaneId) => PaneLaunchSpec,
  nameOf: (pane: PaneId) => string | undefined,
  session: (pane: PaneId) => string | undefined,
  seen: Map<string, PaneLaunchSpec>,
  isFocused: (pane: PaneId, session: string | undefined) => boolean,
  named?: NamedSplits,
): { tree: PaneTreeSpec; focused: boolean } | undefined {
  if (root.kind === "pane") {
    const key = session(root.id);
    const current = launch(root.id);
    if (key !== undefined) {
      const first = seen.get(key);
      if (first) {
        // Only one attachment is restored for all these windows. The agent
        // can be in a later window while the first one displays a shell.
        if (
          first.kind === "session" &&
          current.kind === "session" &&
          first.witness === current.witness &&
          !first.conversation &&
          current.conversation
        ) {
          first.conversation = current.conversation;
        }
        return undefined;
      }
      seen.set(key, current);
    }
    const name = nameOf(root.id);
    return {
      tree: { kind: "pane", launch: current, ...(name ? { name } : {}) },
      focused: isFocused(root.id, key),
    };
  }
  const kept = root.children.flatMap((child, index) => {
    const saved = treeOf(child, launch, nameOf, session, seen, isFocused, named);
    return saved ? [{ ...saved, index }] : [];
  });
  if (kept.length === 0) return undefined;
  const [only] = kept;
  if (kept.length === 1 && only) return only;
  const focusedChild = kept.findIndex((child) => child.focused);
  const tree: PaneTreeSpec = {
    kind: "split",
    direction: root.direction,
    sizes: kept.map((k) => root.sizes[k.index] ?? 1),
    children: kept.map((k) => k.tree),
    ...(focusedChild > 0 ? { focusedChild } : {}),
  };
  named?.set(root, { tree, indices: kept.map((k) => k.index) });
  return { tree, focused: focusedChild >= 0 };
}

/**
 * The open tabs as the backend keeps them, each with its placement. No
 * project's selection is kept yet. A session attached as a tab is kept once,
 * by its key, however many of its windows show as panes: a restore attaches
 * it again and the host says which windows it has. O(P) for P panes.
 */
export function workspaceSpecOf(
  snapshot: WorkspaceSnapshot,
  specOf: (pane: PaneId) => SessionSpec | undefined,
  detachedOf: (pane: PaneId) => boolean = () => false,
  nameOf: (pane: PaneId) => string | undefined = () => undefined,
  named?: NamedSplits,
): WorkspaceSpec {
  const tabs = snapshot.tabs;
  const active = snapshot.tabs.find((tab) => tab.id === snapshot.activeTabId);
  const activeTab = active?.id;
  return {
    tabs: tabs.map((tab) => {
      const focusedSession = sessionOf(specOf(tab.focused));
      return {
        id: tab.id,
        // Only a name the user gave is kept. A tab without one is named by
        // what runs in it, which for a typed-in connection is its endpoint.
        title: tab.name ?? "",
        // Home is local in a saved workspace, even when its live pane reaches a saved host.
        hostId: tab.project === HOME_PROJECT ? null : tab.host,
        projectId: tab.project,
        kind: tab.kind,
        folder: tab.folder ?? null,
        tree:
          tab.kind === "preview"
            ? { kind: "pane", launch: { kind: "preview", rule: tab.previewRule ?? null } }
            : tab.diff
              ? {
                  kind: "pane" as const,
                  launch: {
                    kind: "diff" as const,
                    path: tab.diff.path,
                    root: tab.diff.root,
                    scope: tab.diff.scope,
                    opener: tab.opener ?? null,
                    editorPath: tab.diff.editorPath ?? null,
                  },
                }
              : (treeOf(
                  tab.root,
                  (pane) => launchOf(specOf(pane), detachedOf(pane)),
                  nameOf,
                  (pane) => sessionOf(specOf(pane)),
                  new Map(),
                  (pane, session) =>
                    pane === tab.focused || (session !== undefined && session === focusedSession),
                  named,
                )?.tree ?? { kind: "pane", launch: { kind: "local" } }),
      };
    }),
    activeTab: tabs.some((tab) => tab.id === activeTab) ? (activeTab ?? null) : null,
    selections: [],
  };
}

/** A kept tab as a template to open, each pane through `open`. O(n). */
export function templateOf(
  tree: PaneTreeSpec,
  open: (launch: PaneLaunchSpec) => SessionSpec,
): Template<SessionSpec> {
  if (tree.kind === "pane") {
    return { kind: "pane", spec: open(tree.launch), ...(tree.name ? { name: tree.name } : {}) };
  }
  return {
    kind: "split",
    direction: tree.direction,
    // A share the backend could not keep comes back as `null`: an equal one.
    sizes: tree.sizes.map((size) => size ?? 1),
    children: tree.children.map((child) => templateOf(child, open)),
  };
}

/**
 * Saves at most once per task: a burst of changes in one turn of the event
 * loop sends one copy, the last. Copies go one after another, so the
 * backend never takes an older one after a newer; it spaces the writes.
 */
export class WorkspaceSaver {
  readonly #client: WorkspacesClient;
  readonly #current: () => WorkspaceSpec;
  readonly #onFailure: (error: unknown) => void;
  #failed = false;
  #queued = false;
  #sending: Promise<void> = Promise.resolve();

  constructor(
    client: WorkspacesClient,
    current: () => WorkspaceSpec,
    onFailure: (error: unknown) => void,
  ) {
    this.#client = client;
    this.#current = current;
    this.#onFailure = onFailure;
  }

  changed(): void {
    if (this.#queued) return;
    this.#queued = true;
    queueMicrotask(() => {
      if (this.#queued) this.#send();
    });
  }

  /**
   * Sends what is queued and resolves once the backend has every copy,
   * including copies of changes made while it waited.
   */
  async drain(): Promise<void> {
    if (this.#queued) this.#send();
    const sending = this.#sending;
    await sending;
    if (this.#queued || sending !== this.#sending) await this.drain();
  }

  #send(): void {
    this.#queued = false;
    const workspace = this.#current();
    this.#sending = this.#sending.then(async () => {
      try {
        await this.#client.save(workspace);
        this.#failed = false;
      } catch (error) {
        console.warn("could not save the workspace", error);
        // Focus and layout changes can retry the same rejected tree many times.
        if (!this.#failed) this.#onFailure(error);
        this.#failed = true;
      }
    });
  }
}

/** The key the webview kept its saved workspaces under, before `state.db`. */
const LEGACY_KEY = "tauminus.workspaces";

/**
 * Imports the old saved workspaces once. The key is removed only when the
 * backend has stored and read back its exact text, and only if the text is
 * still the same; otherwise it stays and the reason is returned. Returns
 * what to tell the user, or undefined when there is nothing to tell.
 */
export async function importLegacyWorkspaces(
  storage: Storage | undefined,
  client: WorkspacesClient,
): Promise<string | undefined> {
  let raw: string | null = null;
  try {
    raw = storage?.getItem(LEGACY_KEY) ?? null;
  } catch {
    return undefined;
  }
  if (raw === null) return undefined;
  let report: LegacyImportView;
  try {
    report = await client.importLegacy(raw);
  } catch (error) {
    return `Saved workspaces were not imported: ${error instanceof Error ? error.message : String(error)}`;
  }
  if (report.deleteKey) {
    try {
      if (storage?.getItem(LEGACY_KEY) === raw) storage.removeItem(LEGACY_KEY);
    } catch {
      // The next start finds the same text and removes it then.
    }
  }
  return legacyNotice(report);
}

/** What an import tells the user, or undefined when it did nothing to tell. */
export function legacyNotice(report: LegacyImportView): string | undefined {
  const notes: string[] = [];
  if (report.imported.length > 0) {
    const n = report.imported.length;
    notes.push(`Imported ${n} saved workspace${n === 1 ? "" : "s"}: ${report.imported.join(", ")}`);
  }
  if (report.converted.length > 0) {
    const endpoints = report.converted.map((c) => `${c.endpoint} (${c.workspace})`);
    notes.push(
      `connections typed in by hand are not kept; choose a saved host for ${endpoints.join(", ")}`,
    );
  }
  for (const skip of report.skipped) notes.push(`${skip.workspace} was skipped: ${skip.why}`);
  if (report.kept) notes.push(`Saved workspaces were not imported: ${report.kept}`);
  return notes.length > 0 ? notes.join("; ") : undefined;
}
