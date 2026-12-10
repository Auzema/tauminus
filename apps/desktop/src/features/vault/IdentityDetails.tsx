// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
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

function validity(seconds: string): string {
  if (seconds === "18446744073709551615") return "No expiry";
  const date = new Date(Number(seconds) * 1000);
  return Number.isFinite(date.getTime()) ? date.toLocaleString() : seconds + " seconds after epoch";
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
  const [exporting, setExporting] = useState(false);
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
  return (
    <article>
      <button className="tm-btn" type="button" onClick={onBack}>
        Back to vaults
      </button>
      <h4>{identity.name}</h4>
      <dl>
        <dt>Type</dt>
        <dd>{keyType(identity)}</dd>
        <dt>Vault</dt>
        <dd>Personal vault</dd>
        <dt>Fingerprint</dt>
        <dd>
          <code>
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
            <dd>
              {validity(identity.certificateValidity[0])} to{" "}
              {validity(identity.certificateValidity[1])}
            </dd>
          </div>
        )}
        <dt>Used by</dt>
        <dd>{assignments ? names.join(", ") || "No host yet" : "Host assignments unavailable"}</dd>
      </dl>
      {identity.publicKey && (
        <PublicKey store={store} identity={identity} publicKey={identity.publicKey} tools={tools} />
      )}
      {identity.hasKey &&
        !identity.references.privateKey &&
        (exporting ? (
          <form
            aria-label="Export private key"
            onSubmit={(event) => {
              event.preventDefault();
              const password = new FormData(event.currentTarget).get("masterPassword");
              if (typeof password !== "string" || !password) return;
              event.currentTarget.reset();
              setExporting(false);
              void run(async () => {
                const saved = await store.exportPrivateKey(identity.id, password);
                setMessage(saved ? "Private key exported." : "Export cancelled.");
              });
            }}
          >
            <p>Enter your vault master password, then choose a new file for this private key.</p>
            <label>
              Vault master password
              <input
                className="tm-input"
                name="masterPassword"
                type="password"
                autoComplete="current-password"
                required
              />
            </label>
            <button type="submit" className="tm-btn" disabled={busy}>
              Choose file
            </button>
            <button type="button" className="tm-btn" onClick={() => setExporting(false)}>
              Cancel
            </button>
          </form>
        ) : (
          <button
            type="button"
            className="tm-btn"
            disabled={busy}
            onClick={() => {
              setMessage("");
              setExporting(true);
            }}
          >
            Export private key
          </button>
        ))}
      <div className="flex flex-wrap gap-2">
        <button type="button" className="tm-btn" onClick={onEdit}>
          Rename or edit
        </button>
        {host && host.protocol !== "telnet" && (
          <button
            type="button"
            className="tm-btn"
            disabled={
              busy ||
              !assignments ||
              (assignments.identityByHost.get(host.id) === identity.id && !policyChanges) ||
              reviewed === reviewKey
            }
            onClick={() => {
              if (needsReview) setReviewed(reviewKey);
              else void saveAssignment();
            }}
          >
            Use for {host.label}
          </button>
        )}
        {host && needsReview && reviewed === reviewKey && (
          <fieldset aria-label="Review authentication change">
            <legend>Change authentication for {host.label}?</legend>
            <p>
              Current methods: {methods.join(", ") || "inherited defaults"}. New methods:{" "}
              {login.methods?.join(", ")}.
            </p>
            {files.length > 0 && <p>Key files being replaced: {files.join(", ")}.</p>}
            <p>
              {login.identitiesOnly
                ? "Only the selected identity will be offered for public-key authentication."
                : "The selected identity will be used for password authentication."}
            </p>
            <button
              className="tm-btn"
              type="button"
              disabled={busy}
              onClick={() => setReviewed(undefined)}
            >
              Cancel
            </button>
            <button
              className="tm-btn"
              type="button"
              disabled={busy || !assignments}
              onClick={() => void saveAssignment()}
            >
              Apply authentication change
            </button>
          </fieldset>
        )}
        {!confirm && (
          <button type="button" className="tm-btn tm-btn-danger" onClick={() => setConfirm(true)}>
            Delete
          </button>
        )}
      </div>
      {confirm && (
        <fieldset aria-label="Delete identity">
          <p>
            Delete {identity.name}?{" "}
            {!assignments
              ? "Host assignments are unavailable. Reload saved hosts and connection settings to review them."
              : names.length
                ? "Hosts using this identity: " + names.join(", ")
                : "No host uses this identity."}
          </p>
          {!assignments && (
            <button
              type="button"
              className="tm-btn"
              disabled={busy}
              onClick={() => void run(reloadAssignments)}
            >
              Reload assignments
            </button>
          )}
          <button
            type="button"
            className="tm-btn"
            disabled={busy}
            onClick={() => setConfirm(false)}
          >
            Cancel
          </button>
          <button
            type="button"
            className="tm-btn tm-btn-danger"
            disabled={busy || !assignments}
            onClick={() =>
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
              })
            }
          >
            Confirm delete
          </button>
        </fieldset>
      )}
      <output>{message}</output>
    </article>
  );
}
