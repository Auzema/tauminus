// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import { Button } from "@/design/Button.tsx";
import { ArrowLeft, KeyMark, Pencil, Refresh, Server, Trash } from "@/design/icons.tsx";
import { SessionCommandError, type IdentityView, type SettingsSpec } from "@/ipc/index.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { authSettings, formFrom, withIdentity } from "@/features/hosts/add-host.ts";
import type { indexAssignments } from "./assignments.ts";
import { managerName } from "./references.ts";
import { PublicKey, type KeyTools } from "./PublicKey.tsx";
import type { VaultStore } from "./vault-store.ts";

export function keyType(identity: IdentityView) {
  if (identity.certificateValidity) return "SSH certificate";
  return (
    identity.publicKey?.split(" ")[0] ??
    (identity.hasKey ? "SSH key" : identity.hasPassword ? "Password" : "Username")
  );
}

export function Fingerprint({ line, short = false }: { line: string | null; short?: boolean }) {
  const [result, setResult] = useState<{ line: string; fp: string }>();
  useEffect(() => {
    let current = true;
    async function readFingerprint(value: string) {
      const encoded = value.trim().split(/\s+/)[1];
      if (!encoded) return;
      const bytes = Uint8Array.from(atob(encoded), (c) => c.charCodeAt(0));
      const digest = await crypto.subtle.digest("SHA-256", bytes);
      const fp =
        "SHA256:" + btoa(String.fromCharCode(...new Uint8Array(digest))).replace(/=+$/, "");
      if (current) setResult({ line: value, fp });
    }
    if (line) void readFingerprint(line).catch(() => {});
    return () => {
      current = false;
    };
  }, [line]);
  return result && result.line === line
    ? short
      ? result.fp.slice(0, 19) + "..."
      : result.fp
    : "Unavailable";
}

function moment(seconds: string): string {
  const date = new Date(Number(seconds) * 1000);
  return Number.isFinite(date.getTime()) ? date.toLocaleString() : seconds + " seconds after epoch";
}

/**
 * A certificate's `[valid after, valid before]` in seconds, read as
 * `ssh-keygen -L` reads it: 0 is no start and u64::MAX is no end.
 */
export function certificateValidity([after, before]: readonly [string, string]): string {
  const start = after !== "0";
  const end = before !== "18446744073709551615";
  if (start && end) return moment(after) + " to " + moment(before);
  if (start) return "From " + moment(after);
  if (end) return "Until " + moment(before);
  return "Forever";
}

export function IdentityDetails({
  identity,
  assignments,
  tools,
  store,
  onBack,
  onEdit,
}: {
  identity: IdentityView;
  assignments: ReturnType<typeof indexAssignments> | undefined;
  tools: KeyTools;
  store: VaultStore;
  onBack: () => void;
  onEdit: () => void;
}) {
  const [confirm, setConfirm] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const names = assignments?.labelsByIdentity.get(identity.id) ?? [];
  const host = tools.host;
  async function reloadAssignments() {
    await Promise.all([tools.shell.hosts.load(), tools.shell.settings.load()]);
  }
  const [reviewed, setReviewed] = useState<string>();
  const login: SettingsSpec =
    host && (identity.hasKey || identity.hasPassword)
      ? authSettings(withIdentity(formFrom(host, [identity]), identity), host)
      : { identity: identity.id };
  const methods = host?.settings.methods ?? host?.target?.methods ?? [];
  const files = host?.settings.identityFiles ?? host?.target?.identityFiles ?? [];
  const only = host?.settings.identitiesOnly ?? host?.target?.identitiesOnly ?? false;
  const policyChanges =
    !!login.methods &&
    (JSON.stringify(methods) !== JSON.stringify(login.methods) ||
      JSON.stringify(files) !== JSON.stringify(login.identityFiles ?? []) ||
      only !== (login.identitiesOnly ?? false));
  const reviewKey = JSON.stringify([host?.id, identity.id, methods, files, only, login]);
  const needsReview = policyChanges && (methods.length > 0 || files.length > 0 || only);
  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    setMessage("");
    try {
      await action();
    } catch (error) {
      setMessage(messageOf(error));
    } finally {
      setBusy(false);
    }
  };
  async function saveAssignment() {
    if (!host) return;
    await run(async () => {
      await tools.shell.hosts.saveHost({
        id: host.id,
        label: host.label,
        address: host.address,
        group: host.group,
        tags: host.tags,
        protocol: host.protocol,
        settings: { ...host.settings, ...login },
      });
      setReviewed(undefined);
      setMessage(host.label + " now uses " + identity.name);
    });
  }
  const deleteIdentity = () =>
    void run(async () => {
      if (!assignments) return;
      const acknowledged = tools.hosts
        .filter((saved) => assignments.identityByHost.get(saved.id) === identity.id)
        .map<[string, string]>((saved) => [saved.id, saved.label]);
      try {
        await store.deleteIdentity(identity.id, acknowledged);
      } catch (error) {
        if (error instanceof SessionCommandError && error.code === "needs_review") {
          await reloadAssignments();
        }
        throw error;
      }
      onBack();
    });
  return (
    <article className="tm-keys-form">
      <button className="tm-keys-back" type="button" onClick={onBack}>
        <ArrowLeft /> Back to vaults
      </button>
      <h4>
        <KeyMark />
        {identity.name}
      </h4>
      <dl>
        <dt>Type</dt>
        <dd>{keyType(identity)}</dd>
        <dt>Vault</dt>
        <dd>Personal vault</dd>
        <dt>Fingerprint</dt>
        <dd>
          <code className="tm-keys-mono">
            <Fingerprint line={identity.publicKey} />
          </code>
        </dd>
        <dt>Private key</dt>
        <dd>
          {identity.references.privateKey
            ? managerName(identity.references.privateKey.manager)
            : identity.hasKey
              ? "Stored in Personal vault"
              : "None stored"}
        </dd>
        {Object.entries(identity.references).map(
          ([slot, ref]) =>
            ref && (
              <div key={slot}>
                <dt>
                  {slot === "privateKey"
                    ? "Key"
                    : slot === "passphrase"
                      ? "Passphrase"
                      : "Password"}{" "}
                  source
                </dt>
                <dd>{managerName(ref.manager)}</dd>
              </div>
            ),
        )}
        {identity.certificateValidity && (
          <div>
            <dt>Certificate validity</dt>
            <dd>{certificateValidity(identity.certificateValidity)}</dd>
          </div>
        )}
        <dt>Used by</dt>
        <dd>{assignments ? names.join(", ") || "No host yet" : "Host assignments unavailable"}</dd>
      </dl>
      {identity.publicKey && (
        <PublicKey store={store} identity={identity} publicKey={identity.publicKey} tools={tools} />
      )}
      <div className="tm-keys-actions">
        {host && host.protocol !== "telnet" && (
          <Button
            variant="primary"
            icon={<Server />}
            disabled={
              busy ||
              !assignments ||
              (assignments.identityByHost.get(host.id) === identity.id && !policyChanges) ||
              reviewed === reviewKey
            }
            {...(assignments?.identityByHost.get(host.id) === identity.id
              ? { reason: `${host.label} already uses ${identity.name}` }
              : {})}
            onClick={() => {
              if (needsReview) setReviewed(reviewKey);
              else void saveAssignment();
            }}
          >
            Use for {host.label}
          </Button>
        )}
        <Button icon={<Pencil />} onClick={onEdit}>
          Rename or edit
        </Button>
        {!confirm && (
          <Button variant="danger" icon={<Trash />} onClick={() => setConfirm(true)}>
            Delete
          </Button>
        )}
      </div>
      {host && needsReview && reviewed === reviewKey && (
        <fieldset className="tm-keys-confirm" aria-label="Review authentication change">
          <legend>Change authentication for {host.label}?</legend>
          <p>
            Current methods: {methods.join(", ") || "inherited defaults"}. New methods:{" "}
            {login.methods?.join(", ")}.
          </p>
          {files.length > 0 && <p>Key files being replaced: {files.join(", ")}.</p>}
          <p className="tm-keys-hint">
            {login.identitiesOnly
              ? "Only the selected identity will be offered for public-key authentication."
              : "The selected identity will be used for password authentication."}
          </p>
          <div className="tm-keys-actions">
            <Button disabled={busy} onClick={() => setReviewed(undefined)}>
              Cancel
            </Button>
            <Button
              variant="primary"
              disabled={busy || !assignments}
              onClick={() => void saveAssignment()}
            >
              Apply authentication change
            </Button>
          </div>
        </fieldset>
      )}
      {confirm && (
        <fieldset className="tm-keys-confirm" aria-label="Delete identity">
          <p>
            Delete {identity.name}?{" "}
            {!assignments
              ? "Host assignments are unavailable. Reload saved hosts and connection settings to review them."
              : names.length
                ? "Hosts using this identity: " + names.join(", ")
                : "No host uses this identity."}
          </p>
          <div className="tm-keys-actions">
            {!assignments && (
              <Button
                icon={<Refresh />}
                disabled={busy}
                onClick={() => void run(reloadAssignments)}
              >
                Reload assignments
              </Button>
            )}
            <Button disabled={busy} onClick={() => setConfirm(false)}>
              Cancel
            </Button>
            <Button
              variant="danger"
              icon={<Trash />}
              disabled={busy || !assignments}
              onClick={deleteIdentity}
            >
              Confirm delete
            </Button>
          </div>
        </fieldset>
      )}
      <output className="tm-keys-done">{message}</output>
    </article>
  );
}
