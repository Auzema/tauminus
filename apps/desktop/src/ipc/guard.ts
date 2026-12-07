// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Channel } from "@tauri-apps/api/core";

import {
  type ApprovalView,
  type CommandError,
  commands,
  type GuardApprovalEventView,
  type GuardDecisionView,
  type GuardHelperStatusView,
  type GuardInstallResultView,
  type GuardReplyView,
  type HostActionView,
  type InstallOfferView,
  type InstallRequestView,
  type RemoveStepView,
  type CheckedLoginView,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type {
  ApprovalView,
  CheckedLoginView,
  GuardApprovalEventView,
  GuardDecisionView,
  GuardHelperStatusView,
  GuardInstallResultView,
  GuardReplyView,
  HostActionView,
  InstallOfferView,
  InstallRequestView,
  RemoveStepView,
};

/**
 * The guard of the guarded hosts (ADR 0045, ADR 0043): what a host has of the
 * guard helper, the install the user asks for, the calls that wait for the
 * user, and the reply to one. `features/hosts/GuardHelper.tsx` builds the
 * Install helper and Update helper actions on it.
 */
export interface GuardClient {
  /**
   * What `hostId` has of the helper and of its broker. Reads the host and
   * changes nothing on it. A helper that is missing, older or unusable says why
   * in `reason`, names the `action` that cures it and carries the `offer` the
   * action confirms.
   */
  helperStatus(hostId: string): Promise<GuardHelperStatusView>;
  /**
   * The login `hostId` resolves to now, read without connecting and without
   * reading the host; `null` when it resolves to none. A view shows a status
   * only while its `login.binding` is this one's.
   */
  helperLogin(hostId: string): Promise<CheckedLoginView | null>;
  /**
   * Installs the helper after the user's yes. `request` carries the digest of
   * the offer as it was shown, and the host name typed when the offer asks for it
   * (`confirmRequired`; the name is not in the offer): the backend reads the host
   * again, recomputes the digest and installs only if it still is what the user
   * saw. Nothing is written to a host by any other call. The call itself is the
   * consent: a native confirmation is not part of it.
   */
  installHelper(request: InstallRequestView): Promise<GuardInstallResultView>;
  /**
   * Answers a call that waits. Refused when the call ended (`not_found`), when
   * the revision is not the one it was held under (`not_allowed`: the policy
   * changed and the agent has to ask again), when the guard is not running, or
   * when an Allow lacks the typed host name the call asks for
   * (`needs_confirmation`, see `confirmRequired`); a Deny never needs it.
   */
  reply(reply: GuardReplyView): Promise<void>;
  /**
   * The calls that wait now, each once, then every new one and the end of
   * each. A `closed` event ends this subscription: the backend dropped it
   * because the view fell behind, and `approvals` again gives the pending calls
   * once more. Resolves with the function that stops this listener.
   */
  approvals(onEvent: (event: GuardApprovalEventView) => void): Promise<() => void>;
}

/** One string per call, to keep calls in a map: the same call, the same string. */
export function approvalId(call: { hostId: string; run: string; id: string }): string {
  return JSON.stringify([call.hostId, call.run, call.id]);
}

/** The reply that answers `approval` with `decision`, under the revision it was held under. */
export function replyTo(
  approval: ApprovalView,
  decision: GuardDecisionView,
  confirmName: string | null = null,
): GuardReplyView {
  return {
    hostId: approval.hostId,
    run: approval.run,
    id: approval.id,
    revision: approval.revision,
    decision,
    confirmName,
  };
}

/**
 * The request that confirms `offer` for `hostId`. `typedName` is what the user
 * typed when the offer asks for the host name.
 */
export function installRequest(
  hostId: string,
  offer: InstallOfferView,
  typedName: string | null = null,
): InstallRequestView {
  return { hostId, digest: offer.digest, confirmName: typedName };
}

/** The pending calls after `event`, in a map by {@link approvalId}. O(1) per event. */
export function applyApprovalEvent(
  pending: Map<string, ApprovalView>,
  event: GuardApprovalEventView,
): Map<string, ApprovalView> {
  if (event.kind === "request") pending.set(approvalId(event.approval), event.approval);
  else if (event.kind === "withdrawn") pending.delete(approvalId(event));
  else if (event.kind === "closed") pending.clear();
  return pending;
}

async function unwrap<T>(
  call: Promise<{ status: "ok"; data: T } | { status: "error"; error: CommandError }>,
): Promise<T> {
  const result = await call;
  if (result.status === "error") throw new SessionCommandError(result.error);
  return result.data;
}

/**
 * The one backend stream of this page, shared by every listener: the backend
 * caps its subscriptions, so a view that mounts again joins the stream instead
 * of opening another.
 */
interface Shared {
  readonly listeners: Set<(event: GuardApprovalEventView) => void>;
  readonly opened: Promise<unknown>;
  pending: Map<string, ApprovalView>;
}

let shared: Shared | undefined;

function share(): Shared {
  if (shared) return shared;
  const channel = new Channel<GuardApprovalEventView>();
  const created: Shared = {
    listeners: new Set(),
    opened: unwrap(commands.guardApprovals(channel)),
    pending: new Map(),
  };
  channel.onmessage = (event) => {
    // A ping only shows the channel is alive.
    if (event.kind === "alive") return;
    created.pending = applyApprovalEvent(created.pending, event);
    // The backend dropped this subscription: the next listener opens another.
    if (event.kind === "closed" && shared === created) shared = undefined;
    for (const listener of created.listeners) listener(event);
  };
  // A failed open is tried again by the next listener.
  created.opened.catch(() => {
    if (shared === created) shared = undefined;
  });
  shared = created;
  return created;
}

export const tauriGuard: GuardClient = {
  helperStatus: (hostId) => unwrap(commands.guardHelperStatus(hostId)),
  helperLogin: (hostId) => unwrap(commands.guardHelperLogin(hostId)),
  installHelper: (request) => unwrap(commands.guardHelperInstall(request)),
  reply: async (reply) => {
    await unwrap(commands.guardReply(reply));
  },
  async approvals(onEvent) {
    const stream = share();
    // A listener that joins late is told what waits, once.
    for (const approval of stream.pending.values()) onEvent({ kind: "request", approval });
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
};
