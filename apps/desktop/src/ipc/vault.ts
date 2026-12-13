// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type AgentTokenReviewView,
  type IdentityEdit,
  type IdentityView as WireIdentity,
  type KnownHostView,
  type KeyKindSpec,
  type SecretRefSpec,
  type SecretRefsSpec,
  type VaultStatusSpec,
  commands,
} from "./bindings.ts";
import { type PromptHandler, SessionCommandError, promptChannel } from "./sessions.ts";

// The editor uses the same slot names for displaying and saving references.
export type IdentityView = Omit<WireIdentity, "references"> & { references: SecretRefsSpec };

export type {
  AgentTokenReviewView,
  KnownHostView,
  IdentityEdit,
  KeyKindSpec,
  SecretRefSpec,
  SecretRefsSpec,
  VaultStatusSpec,
};

/** The vault. Secrets go in; only whether one is stored comes back. */
export interface VaultClient {
  status(): Promise<VaultStatusSpec>;
  create(password: string): Promise<void>;
  unlock(password: string): Promise<void>;
  unlockWithKeychain(): Promise<void>;
  lock(): Promise<void>;
  touch(): Promise<void>;
  setIdle(minutes: number): Promise<void>;
  /** Resolves to why the keychain was turned off, if it refused its new
   * key; the password changed either way. */
  changePassword(current: string, next: string): Promise<string | null>;
  /** Turning it on takes the master password again. */
  setKeychain(on: boolean, password?: string): Promise<void>;
  /** Makes keychain unlock ask the OS to confirm the user is present, or
   * stop asking; the OS asks once now, either way. */
  setPresence(on: boolean): Promise<void>;
  knownHosts(): Promise<KnownHostView[]>;
  removeKnownHost(line: number, token: string): Promise<void>;
  identities(previewToken?: number): Promise<IdentityView[]>;
  saveIdentity(identity: IdentityEdit): Promise<string>;
  deleteIdentity(id: string, expectedHosts: [string, string][]): Promise<void>;
  /** Adds an identity's public key to `authorized_keys` on a saved host,
   * asking `onPrompt` what a connect to it would ask. */
  installKey(identity: string, host: string, onPrompt: PromptHandler): Promise<void>;
  /**
   * What copying a vault record's token to a host (`null` for This computer)
   * for an agent CLI would do: names only, never the token. Writes nothing.
   */
  reviewAgentToken(
    host: string | null,
    agent: string,
    credentialRecord: string,
  ): Promise<AgentTokenReviewView>;
  /** Runs a reviewed copy once, after the person's yes in a system dialog. */
  copyAgentToken(review: string, host: string | null, agent: string): Promise<void>;
  /** Drops a review; nothing is written. */
  cancelAgentToken(review: string): Promise<boolean>;
}

type Result<T> = Promise<
  | { status: "ok"; data: T }
  | { status: "error"; error: { code: SessionCommandError["code"]; message: string } }
>;

async function unwrap<T>(result: Result<T>): Promise<T> {
  const outcome = await result;
  if (outcome.status === "error") throw new SessionCommandError(outcome.error);
  return outcome.data;
}

async function done(result: Result<null>): Promise<void> {
  await unwrap(result);
}

export const tauriVault: VaultClient = {
  status: () => unwrap(commands.vaultStatus()),
  create: (password) => done(commands.vaultCreate(password)),
  unlock: (password) => done(commands.vaultUnlock(password)),
  unlockWithKeychain: () => done(commands.vaultUnlockKeychain()),
  lock: () => done(commands.vaultLock()),
  touch: () => done(commands.vaultTouch()),
  setIdle: (minutes) => done(commands.vaultSetIdle(minutes)),
  changePassword: (current, next) => unwrap(commands.vaultChangePassword(current, next)),
  setKeychain: (on, password) => done(commands.vaultSetKeychain(on, password ?? null)),
  setPresence: (on) => done(commands.vaultSetPresence(on)),
  knownHosts: () => unwrap(commands.knownHostsList()),
  removeKnownHost: (line, token) => done(commands.knownHostRemove(line, token)),
  identities: async (previewToken) =>
    (await unwrap(commands.identitiesList(previewToken ?? null))).map(
      ({ references, ...identity }) =>
        Object.assign(identity, {
          references: {
            password: references.passwordRef,
            privateKey: references.privateKeyRef,
            passphrase: references.passphraseRef,
          },
        }),
    ),
  saveIdentity: (identity) => unwrap(commands.identitySave(identity)),
  deleteIdentity: (id, expectedHosts) => done(commands.identityDelete(id, expectedHosts)),
  installKey: (identity, host, onPrompt) => {
    const prompts = promptChannel(onPrompt);
    return done(commands.identityInstall(identity, host, prompts));
  },
  reviewAgentToken: (host, agent, credentialRecord) =>
    unwrap(commands.agentTokenReview(host, agent, credentialRecord)),
  copyAgentToken: (review, host, agent) => done(commands.agentTokenCopy(review, host, agent)),
  cancelAgentToken: (review) => unwrap(commands.agentTokenCancel(review)),
};
