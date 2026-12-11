// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Channel } from "@tauri-apps/api/core";

import {
  type AgentAttentionView,
  type AgentCapabilitiesView,
  type AgentInputConfirmationView,
  type AgentInputGateView,
  type AgentInputGuardView,
  type AgentKeyView,
  type AgentListEventView,
  type AgentRowView,
  type AgentStartResultView,
  type AgentStartView,
  type CommandError,
  commands,
  type HookEntryView,
  type HostFamilyView,
  type LaunchModeView,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type {
  AgentAttentionView,
  AgentCapabilitiesView,
  AgentInputConfirmationView,
  AgentInputGateView,
  AgentInputGuardView,
  AgentKeyView,
  AgentListEventView,
  AgentRowView,
  AgentStartResultView,
  AgentStartView,
  LaunchModeView,
};

/**
 * The agent CLIs Tauminus knows and what it can use of each (spec 9.1-R5),
 * and the agent sessions of every host (9.1, 9.2). A missing capability
 * carries its reason; with the `process` source alone the status stays
 * Unknown. The launcher, Settings and the Agents list read it.
 */
export interface AgentsClient {
  hookEntries(host: string | null): Promise<HookEntryView[]>;
  removeHook(host: string | null, id: string): Promise<void>;
  /**
   * One row per agent, in the order the launcher lists them, for a host of
   * `family`. Without it (the host's OS is not known yet), a capability that
   * depends on the OS is `limited` with the condition.
   */
  capabilities(family?: HostFamilyView): Promise<AgentCapabilitiesView[]>;
  /** Returns the started or recovered session, including access when requested. */
  start(request: AgentStartView): Promise<AgentStartResultView>;
  orchestrationActive(key: AgentKeyView): Promise<boolean>;
  revokeOrchestration(key: AgentKeyView): Promise<boolean>;
  /**
   * Streams the Agents list of every host to `onEvent`: every row first,
   * and again after the view fell behind, then one change per update. A
   * lost link marks rows stale and never removes one. Resolves with the
   * function that stops this listener.
   */
  list(onEvent: (event: AgentListEventView) => void): Promise<() => void>;
  /** Reads the record attached to this exact terminal stream at dispatch. */
  gateInput(
    this: void,
    session: number,
    confirmed: AgentInputConfirmationView | null,
  ): AgentInputGateView | Promise<AgentInputGateView>;
  /** Checks an explicit user send into the agent attached to `session`. */
  gateUserSend(
    this: void,
    session: number,
    offerConfirmation?: boolean,
  ): AgentInputGateView | Promise<AgentInputGateView>;
  /** Sends the agent CLI's cancel key: the user asked to stop the turn. */
  cancel(key: AgentKeyView): Promise<void>;
  /** Starts the conversation again in a new session; the old row stays. */
  resume(key: AgentKeyView): Promise<AgentKeyView>;
  /** This device showed the session's result. */
  seen(key: AgentKeyView, device?: "desktop" | "phone", serial?: string): Promise<void>;
  noticePane?(key: AgentKeyView | null): Promise<void>;
  muteNotices?(key: AgentKeyView, muted: boolean | null): Promise<boolean>;
  /** Reads the saved launch mode for `hostId` (`null` is this computer). */
  hostMode(hostId: string | null): Promise<LaunchModeView>;
  /** Sets the saved launch mode for `hostId` (`null` is this computer). */
  setHostMode(hostId: string | null, mode: LaunchModeView): Promise<LaunchModeView>;
  /** Checks an existing launch mode. A running process cannot change its approval arguments. */
  setSessionMode(key: AgentKeyView, mode: LaunchModeView): Promise<LaunchModeView>;
}

/** One string per key, to keep rows in a map: equal keys, equal strings. */
export function agentKeyId(key: AgentKeyView): string {
  return JSON.stringify([key.hostId, key.instance, key.runtimeId]);
}

/** The rows after `event`, in a map by {@link agentKeyId}. O(1) per change. */
export function applyAgentEvent(
  rows: Map<string, AgentRowView>,
  event: AgentListEventView,
): Map<string, AgentRowView> {
  if (event.kind === "rows") {
    return new Map(event.rows.map((row) => [agentKeyId(row.key), row]));
  }
  if (event.kind === "row") rows.set(agentKeyId(event.row.key), event.row);
  else rows.delete(agentKeyId(event.key));
  return rows;
}

async function unwrap<T>(
  call: Promise<{ status: "ok"; data: T } | { status: "error"; error: CommandError }>,
): Promise<T> {
  const result = await call;
  if (result.status === "error") throw new SessionCommandError(result.error);
  return result.data;
}

/**
 * The one backend stream of this page, shared by every listener: the
 * backend caps its subscriptions and has none to release, so a view that
 * mounts again joins the stream instead of opening another.
 */
interface Shared {
  readonly listeners: Set<(event: AgentListEventView) => void>;
  readonly opened: Promise<unknown>;
  rows: Map<string, AgentRowView>;
  /** The backend sent its rows: a listener that joins now gets them. */
  received: boolean;
}

let shared: Shared | undefined;

function share(): Shared {
  if (shared) return shared;
  const channel = new Channel<AgentListEventView>();
  const created: Shared = {
    listeners: new Set(),
    opened: unwrap(commands.agentList(channel)),
    rows: new Map(),
    received: false,
  };
  channel.onmessage = (event) => {
    created.rows = applyAgentEvent(created.rows, event);
    created.received = true;
    for (const listener of created.listeners) listener(event);
  };
  // A failed open is tried again by the next listener.
  created.opened.catch(() => {
    if (shared === created) shared = undefined;
  });
  shared = created;
  return created;
}

export const tauriAgents: AgentsClient = {
  hookEntries: (host) => unwrap(commands.agentHookEntries(host)),
  removeHook: async (host, id) => {
    await unwrap(commands.agentHookRemove(host, id, true));
  },
  capabilities: (family) => commands.agentCapabilities(family ?? null),
  start: (request) => unwrap(commands.agentStart(request)),
  orchestrationActive: (key) => unwrap(commands.agentOrchestrationActive(key)),
  revokeOrchestration: (key) => unwrap(commands.agentOrchestrationRevoke(key)),
  async list(onEvent) {
    const stream = share();
    // A listener that joins late starts from the rows the page holds.
    if (stream.received) onEvent({ kind: "rows", rows: [...stream.rows.values()] });
    stream.listeners.add(onEvent);
    try {
      await stream.opened;
    } catch (error) {
      stream.listeners.delete(onEvent);
      throw error;
    }
    return () => {
      stream.listeners.delete(onEvent);
    };
  },
  gateInput: (session, confirmed) => unwrap(commands.agentGateInput(session, confirmed)),
  gateUserSend: (session, offerConfirmation) =>
    unwrap(commands.agentGateUserSend(session, offerConfirmation ?? null)),
  cancel: async (key) => {
    await unwrap(commands.agentCancel(key));
  },
  resume: (key) => unwrap(commands.agentResume(key)),
  noticePane: async (key) => {
    await unwrap(commands.agentNoticePane(key));
  },
  muteNotices: (key, muted) => unwrap(commands.agentNoticeMute(key, muted)),
  seen: async (key, device, serial) => {
    await unwrap(commands.agentSeen(key, device ?? null, serial ?? null));
  },
  hostMode: (hostId) => unwrap(commands.agentHostMode(hostId)),
  setHostMode: (hostId, mode) => unwrap(commands.agentSetHostMode(hostId, mode)),
  setSessionMode: (key, mode) => unwrap(commands.agentSetSessionMode(key, mode)),
};
