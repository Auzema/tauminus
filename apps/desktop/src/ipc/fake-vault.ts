// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// A vault in memory for end-to-end tests. Only the `e2e` build loads it. It
// keeps secrets to check the write-only rules; the real vault encrypts them.

import { SessionCommandError } from "./sessions.ts";
import type { AgentTokenReviewView, IdentityView, VaultClient, VaultStatusSpec } from "./vault.ts";

interface Stored extends IdentityView {
  password: string | undefined;
  privateKey: string | undefined;
}

/** Write-only secrets: absent keeps the stored one, "" removes it. */
function keep(given: string | null | undefined, kept: string | undefined): string | undefined {
  return given == null ? kept : given === "" ? undefined : given;
}

function fail(code: SessionCommandError["code"], message: string): never {
  throw new SessionCommandError({ code, message });
}

/** The file each agent CLI reads a copied token from. */
const TOKEN_FILES: Record<string, string> = {
  codex: "~/.codex/auth.json",
  "gemini-cli": "~/.gemini/.env",
};

/** The one vault the e2e build shares between the vault and SSH fakes. */
type FakeVault = VaultClient & {
  unlocked(): boolean;
  installed(): string[];
  /** `host agent record` of each copied agent token; never the token. */
  copiedTokens(): string[];
};

let shared: FakeVault | undefined;

export function sharedFakeVault(): FakeVault {
  shared ??= fakeVault(() => {
    const raw = globalThis.localStorage?.getItem("e2e.tauminus.settings");
    const value: unknown = raw && JSON.parse(raw).app?.["vault.idleMinutes"];
    return typeof value === "number" ? value : 15;
  });
  return shared;
}

export function fakeVault(idleSetting?: () => number): FakeVault {
  let password: string | undefined;
  let unlocked = false;
  let attempts = 0;
  let blockedUntil = 0;
  let keychain = false;
  // The fake OS confirms every presence check.
  let presence = false;
  let idleMinutes = 15;
  let next = 1;
  let identities: Stored[] = [];
  const reviews = new Map<string, { host: string | null; agent: string; record: string }>();
  const copied: string[] = [];
  let records = [
    {
      host: "build.test",
      algorithm: "ssh-ed25519",
      fingerprint: "SHA256:fixture",
      source: "Tauminus known_hosts:1",
      status: "Trusted",
      line: 1,
      lineDigest: "fixture",
    },
    {
      host: "old.test",
      algorithm: "ssh-rsa",
      fingerprint: "SHA256:old",
      source: "OpenSSH known_hosts:1",
      status: "Revoked",
      line: 1,
      lineDigest: null,
    },
  ];
  const installed: string[] = [];
  const open = () => {
    if (!unlocked) fail("vault_locked", "the vault is locked");
  };
  const view = ({ password: _p, privateKey: _k, ...shown }: Stored): IdentityView => shown;
  return {
    unlocked: () => unlocked,
    async status(): Promise<VaultStatusSpec> {
      return {
        exists: password !== undefined,
        unlocked,
        keychain: keychain ? { kind: "on", presence } : { kind: "off" },
        presence: { name: "Touch ID", unavailable: null },
        idleMinutes: idleSetting?.() ?? idleMinutes,
      };
    },
    async create(chosen) {
      if (password !== undefined) fail("invalid_argument", "a vault already exists");
      if (Array.from(chosen).length < 8) {
        fail("invalid_argument", "the master password must be 8 to 1024 characters");
      }
      password = chosen;
      unlocked = true;
    },
    async unlock(given) {
      if (password === undefined) fail("not_found", "no vault exists yet");
      if (Date.now() < blockedUntil)
        fail("wrong_password", "Wait 5 minutes before trying the master password again.");
      if (given !== password) {
        attempts++;
        if (attempts === 3) {
          blockedUntil = Date.now() + 300_000;
          attempts = 0;
          fail("wrong_password", "Wait 5 minutes before trying the master password again.");
        }
        fail(
          "wrong_password",
          "the password is wrong. " + (3 - attempts) + " attempts left before a 5-minute lock.",
        );
      }
      attempts = 0;
      blockedUntil = 0;
      unlocked = true;
    },
    async unlockWithKeychain() {
      if (!keychain) fail("unavailable", "the OS keychain is unavailable: off");
      unlocked = true;
    },
    async lock() {
      unlocked = false;
    },
    async touch() {},
    async setIdle(minutes) {
      idleMinutes = minutes;
    },
    async changePassword(current, chosen) {
      open();
      if (current !== password) fail("wrong_password", "the password is wrong");
      password = chosen;
      return null;
    },
    async setKeychain(on, given) {
      if (on && given === undefined) fail("invalid_argument", "the master password is needed");
      if (on && given !== password) fail("wrong_password", "the password is wrong");
      open();
      keychain = on;
      presence = false;
    },
    async setPresence(on) {
      open();
      if (!keychain) fail("invalid_argument", "turn on unlocking with the keychain first");
      presence = on;
    },
    async knownHosts() {
      return [...records];
    },
    async removeKnownHost(line, token) {
      if (!records.some((r) => r.line === line && r.lineDigest === token))
        fail("not_found", "Known host changed");
      records = records.filter((r) => r.line !== line || r.lineDigest !== token);
    },
    async identities() {
      open();
      return identities.map(view).toSorted((a, b) => a.name.localeCompare(b.name));
    },
    async saveIdentity(edit) {
      open();
      const old = identities.find((i) => i.id === edit.id);
      // As the vault: a record that held a copied agent token never syncs.
      if (old?.deviceOnly && edit.sync === true)
        fail(
          "invalid_argument",
          "This identity held an agent token copied to a host. Agent tokens never sync, so it stays on this device.",
        );
      const generated = edit.generate ? `${edit.generate}-${next}` : undefined;
      const stored: Stored = {
        id: edit.id ?? `identity${next++}`,
        name: edit.name.trim(),
        user: edit.user || null,
        password: keep(edit.password, old?.password),
        privateKey: generated ?? keep(edit.privateKey, old?.privateKey),
        hasPassword: false,
        hasKey: false,
        sync: !old?.deviceOnly && (edit.sync ?? old?.sync ?? false),
        deviceOnly: old?.deviceOnly ?? false,
        references: edit.references ?? old?.references ?? {},
        certificateValidity: edit.certificate
          ? ["0", "18446744073709551615"]
          : edit.privateKey != null || edit.generate || edit.references?.privateKey
            ? null
            : (old?.certificateValidity ?? null),
        publicKey: generated
          ? `ssh-${edit.generate} AAAAC3NzaC1lZDI1NTE5AAAAIAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA tauminus-${edit.name.trim()}`
          : edit.privateKey === "" || edit.references?.privateKey
            ? null
            : edit.privateKey
              ? "ssh-ed25519 AAAAfake"
              : (old?.publicKey ?? null),
      };
      if (!stored.name) fail("invalid_argument", "a name must be 1 to 128 characters");
      // As the vault: a slot holds a secret or a reference, and a reference
      // keeps the identity off sync.
      const refs = { ...stored.references };
      const typedPassword = Boolean(edit.password);
      const typedKey = Boolean(edit.privateKey) || Boolean(edit.generate);
      if (edit.references) {
        const typedPassphrase = Boolean(edit.passphrase);
        if (
          (typedPassword && refs.password) ||
          (typedKey && refs.privateKey) ||
          (typedPassphrase && refs.passphrase)
        ) {
          fail(
            "invalid_argument",
            "a secret is kept in the vault or in a password manager, not both",
          );
        }
      } else {
        if (typedPassword) refs.password = null;
        if (typedKey) refs.privateKey = null;
      }
      if (refs.password) stored.password = undefined;
      if (refs.privateKey) stored.privateKey = undefined;
      stored.references = refs;
      if (stored.sync && (refs.password || refs.privateKey || refs.passphrase)) {
        fail(
          "invalid_argument",
          "an identity that reads a password manager is not shared through sync",
        );
      }
      stored.hasPassword = stored.password !== undefined || Boolean(stored.references.password);
      stored.hasKey = stored.privateKey !== undefined || Boolean(stored.references.privateKey);
      identities = [...identities.filter((i) => i.id !== stored.id), stored];
      return stored.id;
    },
    async installKey(identity, host, onPrompt) {
      open();
      const found = identities.find((i) => i.id === identity);
      if (!found?.publicKey) fail("invalid_argument", "this identity has no key to install");
      // As a connect would: the host's key first.
      const answer = await onPrompt({
        kind: "unknownHostKey",
        host,
        port: 22,
        algorithm: "ssh-ed25519",
        fingerprint: "SHA256:fake",
        certificateExpected: false,
      });
      if (answer.kind !== "trustHostKey") fail("cancelled", "the host key was not trusted");
      // Then the host's own sign-in, as for a host with no identity.
      const signIn = await onPrompt({ kind: "password", endpoint: `me@${host}` });
      if (signIn.kind !== "secret" || !signIn.value) fail("auth_failed", "no password");
      installed.push(`${host} ${found.publicKey}`);
    },
    installed: () => installed,
    async reviewAgentToken(host, agent, credentialRecord) {
      open();
      const destination = TOKEN_FILES[agent];
      if (!destination) fail("unsupported", "this agent reads its token from no file");
      const found = identities.find((i) => i.id === credentialRecord);
      if (!found?.hasPassword) fail("not_found", "the vault record is gone or has no password");
      if (found.sync) fail("not_allowed", "this vault record is shared through sync");
      const review = `review${next++}`;
      reviews.set(review, { host, agent, record: credentialRecord });
      // A saved host in the e2e build has one other account.
      const names = host === null ? [] : ["alice"];
      const others: AgentTokenReviewView["otherUsers"] = {
        kind: "known",
        count: names.length,
        names,
        sessions: 0,
      };
      return {
        review,
        host,
        hostLabel: host ?? "This computer",
        agent,
        agentName: agent === "codex" ? "Codex" : "Gemini CLI",
        credentialRecordName: found.name,
        destination,
        otherUsers: others,
        shared: names.length > 0,
      };
    },
    async copyAgentToken(review, host, agent) {
      open();
      const pending = reviews.get(review);
      reviews.delete(review);
      if (!pending) fail("stale", "this review expired or was cancelled");
      if (pending.host !== host || pending.agent !== agent) fail("stale", "the host changed");
      const record = identities.find((i) => i.id === pending.record);
      if (record?.sync) fail("not_allowed", "this vault record is shared through sync");
      if (record) record.deviceOnly = true;
      copied.push(`${host ?? "local"} ${agent} ${pending.record}`);
    },
    async cancelAgentToken(review) {
      return reviews.delete(review);
    },
    copiedTokens: () => copied,
    async deleteIdentity(id) {
      open();
      identities = identities.filter((i) => i.id !== id);
    },
  };
}
