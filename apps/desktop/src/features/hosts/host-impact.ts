// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What deleting a saved host touches (spec 4.1-R6, 25.3): its open sessions,
// tabs, tunnels and transfers. Nothing on the machine itself is deleted.

import type { QuitTransfersState } from "@/features/lifecycle/quit-impact.ts";
import type { SessionSpec, TransferView } from "@/ipc/index.ts";

/** One pane of a tab as the delete question sees it. */
export interface ImpactPane {
  readonly spec: SessionSpec | undefined;
  /** A session runs, or starts, in it. */
  readonly live: boolean;
}

/** A tab placed on the host, with the panes it holds. */
export interface ImpactTab {
  readonly id: string;
  readonly name: string;
  readonly closes?: boolean;
  readonly panes: readonly ImpactPane[];
}

export interface HostImpactInput {
  /** The saved host being deleted. */
  readonly host: string;
  readonly tabs: readonly ImpactTab[];
  /** The host of a pane's session, by the same rule the tabs use. */
  readonly hostOf: (spec: SessionSpec | undefined) => string | undefined;
  /** What each tunnel of the host that listens now is called. */
  readonly tunnels: readonly string[];
  readonly transfers: QuitTransfersState;
}

export interface HostImpact {
  /** Names of the tabs that close. */
  readonly tabs: readonly string[];
  /** One name per live session of the host in those tabs. */
  readonly sessions: readonly string[];
  readonly tunnels: readonly string[];
  /** File names of the transfers that wait, run or are paused. */
  readonly transfers: readonly string[];
  readonly transfersStatus: QuitTransfersState["kind"];
  readonly transfersError: string | undefined;
  /** Whether anything at all is open on the host. */
  readonly open: boolean;
}

function isActive(transfer: TransferView): boolean {
  const { kind } = transfer.status;
  return kind === "queued" || kind === "transferring" || kind === "paused" || kind === "conflict";
}

/** The label a pane's session is listed by. */
function labelOf(spec: SessionSpec | undefined, fallback: string): string {
  return spec && "label" in spec && spec.label !== "" ? spec.label : fallback;
}

/**
 * Everything deleting `input.host` would touch. A pane counts when its
 * session is the host's and runs. O(P + T) for P panes and T transfers.
 */
export function computeHostImpact(input: HostImpactInput): HostImpact {
  const sessions: string[] = [];
  for (const tab of input.tabs) {
    for (const pane of tab.panes) {
      if (!pane.live || input.hostOf(pane.spec) !== input.host) continue;
      sessions.push(labelOf(pane.spec, tab.name));
    }
  }
  const transfers =
    input.transfers.kind === "ready"
      ? input.transfers.transfers
          .filter((transfer) => isActive(transfer) && transfer.hosts.includes(input.host))
          .map((transfer) => transfer.name)
      : [];
  const tabs = input.tabs.filter((tab) => tab.closes !== false).map((tab) => tab.name);
  return {
    tabs,
    sessions,
    tunnels: input.tunnels,
    transfers,
    transfersStatus: input.transfers.kind,
    transfersError: input.transfers.kind === "error" ? input.transfers.message : undefined,
    open:
      tabs.length > 0 || sessions.length > 0 || input.tunnels.length > 0 || transfers.length > 0,
  };
}
