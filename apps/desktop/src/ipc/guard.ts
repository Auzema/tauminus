// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type CommandError,
  commands,
  type GuardHelperStatusView,
  type GuardInstallResultView,
  type HostActionView,
  type InstallOfferView,
  type InstallRequestView,
  type RemoveStepView,
  type CheckedLoginView,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type {
  CheckedLoginView,
  GuardHelperStatusView,
  GuardInstallResultView,
  HostActionView,
  InstallOfferView,
  InstallRequestView,
  RemoveStepView,
};

/**
 * The guard helper of a host (ADR 0045): what a host has of it and the
 * install the user asks for. `features/hosts/GuardHelper.tsx` builds the
 * Install helper and Update helper actions on it.
 */
export interface GuardClient {
  /**
   * What `hostId` has of the helper. Reads the host and changes nothing on
   * it. A helper that is missing, older or unusable says why in `reason`,
   * names the `action` that cures it and carries the `offer` the action
   * confirms.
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
   * the offer as it was shown: the backend reads the host again, recomputes
   * the digest and installs only if it still is what the user saw. Nothing is written to a host by any other call. The call itself is the
   * consent: a native confirmation is not part of it.
   */
  installHelper(request: InstallRequestView): Promise<GuardInstallResultView>;
}

/** The request that confirms `offer` for `hostId`. */
export function installRequest(hostId: string, offer: InstallOfferView): InstallRequestView {
  return { hostId, digest: offer.digest };
}

async function unwrap<T>(
  call: Promise<{ status: "ok"; data: T } | { status: "error"; error: CommandError }>,
): Promise<T> {
  const result = await call;
  if (result.status === "error") throw new SessionCommandError(result.error);
  return result.data;
}

export const tauriGuard: GuardClient = {
  helperStatus: (hostId) => unwrap(commands.guardHelperStatus(hostId)),
  helperLogin: (hostId) => unwrap(commands.guardHelperLogin(hostId)),
  installHelper: (request) => unwrap(commands.guardHelperInstall(request)),
};
