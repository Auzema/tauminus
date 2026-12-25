// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Pure Quit impact summary (spec 10-R13, 25.3).
//
// Computes what stops on This computer: local terminal and agent tabs, active
// port forwards, active transfers, and the SSH sessions and agents per host.
// Files with unsaved text are named too: the text lives only in memory, so
// quitting or restarting loses it (ADR 0041).

import { paneIds } from "@/features/workspace/layout.ts";
import type { Tab } from "@/features/workspace/workspace.ts";
import type { HostView, SessionSpec, TransferView } from "@/ipc/index.ts";

export type QuitTransfersState =
  | { readonly kind: "loading" }
  | { readonly kind: "ready"; readonly transfers: readonly TransferView[] }
  | { readonly kind: "error"; readonly message: string };

interface PlainSshHostImpact {
  readonly hostId: string;
  readonly hostName: string;
  readonly count: number;
}

/** An open file whose text is not confirmed saved (ADR 0041). */
interface UnsavedFileImpact {
  readonly projectId: string;
  readonly projectName: string;
  /** Where the project lives: "This computer" or the saved host's name. */
  readonly host: string;
  readonly path: string;
}

/** The line both confirmations show for a file with unsaved text. */
export function unsavedText(file: UnsavedFileImpact): string {
  return `Unsaved changes to ${file.path} (${file.projectName} on ${file.host}) are lost`;
}

/** What the impact reads of an open document; the editor's `EditorDoc` fits. */
interface OpenDocument extends UnsavedFileImpact {
  readonly dirty: boolean;
  /** A write still runs: it may leave other text on disk than the document shows. */
  readonly saving: boolean;
}

/** A terminal that goes on when the app quits, and comes back with it. */
export interface KeptTerminal {
  readonly paneId: string;
  readonly session?: string | undefined;
  readonly title: string;
  /** It runs an agent that may do anything without asking. */
  readonly fullAccess: boolean;
}

export interface QuitImpact {
  /** Local tabs with something that stops. */
  readonly localTabs: number;
  readonly kept: readonly KeptTerminal[];
  /** Open files whose text quitting or restarting may lose: unsaved, or still being written. */
  readonly unsavedFiles: readonly UnsavedFileImpact[];
  readonly activeForwards: number;
  readonly activeTransfers: number;
  readonly transfersStatus:
    | { readonly kind: "loading" }
    | { readonly kind: "ready" }
    | { readonly kind: "error"; readonly message: string };
  readonly plainSshByHost: readonly PlainSshHostImpact[];
}

/** What the impact reads of a terminal whose tab was detached. */
export interface DetachedTerminal {
  readonly spec: SessionSpec;
  readonly outlivesApp?: boolean;
  /** Nobody could tell whether its session runs, and quitting changes nothing about that. */
  readonly mayStillRun?: boolean;
  readonly seeking?: boolean;
  readonly sessionId?: string | undefined;
  readonly title?: string;
  readonly defaultTitle?: string;
}

interface QuitImpactInput {
  readonly tabs: readonly Tab[];
  readonly specOf: (paneId: string) => SessionSpec | undefined;
  /** Whether a pane shows nothing yet and its session, if there is one, goes on. */
  readonly unknownOf?: (paneId: string) => boolean;
  /** Says how a pane goes on without the app; `undefined` for one that stops. */
  readonly keptOf?: (
    paneId: string,
    tab: Tab,
    detached?: DetachedTerminal,
  ) => KeptTerminal | undefined;
  /** Live processes whose tabs were detached during a workspace switch. */
  readonly retained?: readonly { paneId?: string; tab: Tab; terminal: DetachedTerminal }[];
  readonly hosts: readonly HostView[];
  readonly activeForwards: number;
  readonly transfers: readonly TransferView[] | QuitTransfersState;
  /** The editor's open documents, one per project; the dirty and saving ones are listed. */
  readonly documents?: Iterable<OpenDocument>;
}

function activeTransferCount(transfers: readonly TransferView[]): number {
  let count = 0;
  for (const transfer of transfers) {
    if (
      transfer.status.kind === "transferring" ||
      transfer.status.kind === "queued" ||
      transfer.status.kind === "paused" ||
      transfer.status.kind === "conflict"
    ) {
      count += 1;
    }
  }
  return count;
}

/** Computes the Quit impact lists from current workspace, hosts, forwards, and transfers. */
export function computeQuitImpact(input: QuitImpactInput): QuitImpact {
  const hostById = new Map(input.hosts.map((h) => [h.id, h]));
  // A reopened snapshot can reuse tab IDs. Retained split panes share their original tab object.
  const localTabs = new Set<Tab>();
  const plainSshCounts = new Map<string, { hostName: string; count: number }>();

  const kept: KeptTerminal[] = [];
  /** Counts an SSH session under its host; says whether it is one. */
  function countSession(spec: SessionSpec): boolean {
    // A saved-host agent on a plain PTY holds an SSH channel as a shell does.
    if (spec.kind === "plain-agent" && spec.hostId !== null) {
      const entry = plainSshCounts.get(spec.hostId);
      if (entry) entry.count++;
      else
        plainSshCounts.set(spec.hostId, {
          hostName: hostById.get(spec.hostId)?.label ?? spec.hostId,
          count: 1,
        });
      return true;
    }
    if (spec.kind !== "host") return false;
    const key = spec.hostId;
    const fallback = spec.label;
    const entry = plainSshCounts.get(key);
    if (entry) entry.count++;
    else plainSshCounts.set(key, { hostName: hostById.get(key)?.label ?? fallback, count: 1 });
    return true;
  }

  for (const tab of input.tabs) {
    const panes = paneIds(tab.root);
    const local = tab.host === null && (tab.kind === "terminal" || tab.kind === "agent");
    let stops = false;
    for (const paneId of panes) {
      const goesOn = input.keptOf?.(paneId, tab);
      if (goesOn) {
        kept.push(goesOn);
        continue;
      }
      if (input.unknownOf?.(paneId)) continue;
      const spec = input.specOf(paneId);
      // What its host's line counts is not counted again as a local tab.
      if (!spec || !countSession(spec)) stops = true;
    }
    if (local && stops) localTabs.add(tab);
  }
  for (const { tab, terminal, paneId = tab.focused } of input.retained ?? []) {
    if (terminal.mayStillRun || terminal.seeking) continue;
    if (terminal.outlivesApp) {
      kept.push(
        input.keptOf?.(paneId, tab, terminal) ?? {
          paneId,
          session: terminal.sessionId,
          title: tab.name ?? "Terminal",
          fullAccess: false,
        },
      );
    } else if (
      terminal.spec.kind === "local" ||
      terminal.spec.kind === "serial" ||
      (terminal.spec.kind === "plain-agent" && terminal.spec.hostId === null)
    )
      localTabs.add(tab);
    if (!terminal.outlivesApp) countSession(terminal.spec);
  }

  const plainSshByHost: PlainSshHostImpact[] = Array.from(plainSshCounts, ([hostId, entry]) => ({
    hostId,
    hostName: entry.hostName,
    count: entry.count,
  }));

  const transfersState: QuitTransfersState =
    "kind" in input.transfers ? input.transfers : { kind: "ready", transfers: input.transfers };

  const activeTransfers =
    transfersState.kind === "ready" ? activeTransferCount(transfersState.transfers) : 0;
  const transfersStatus =
    transfersState.kind === "error"
      ? { kind: "error" as const, message: transfersState.message }
      : transfersState.kind === "loading"
        ? { kind: "loading" as const }
        : { kind: "ready" as const };

  const unsavedFiles: UnsavedFileImpact[] = [];
  for (const doc of input.documents ?? []) {
    if (!doc.dirty && !doc.saving) continue;
    const { projectId, projectName, host, path } = doc;
    unsavedFiles.push({ projectId, projectName, host, path });
  }

  return {
    localTabs: localTabs.size,
    kept,
    unsavedFiles,
    activeForwards: Math.max(0, input.activeForwards),
    activeTransfers,
    transfersStatus,
    plainSshByHost,
  };
}
