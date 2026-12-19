// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type FormEvent, type ReactNode, useEffect, useState, useSyncExternalStore } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { Radio } from "@/design/Controls.tsx";
import { Button } from "@/design/Button.tsx";
import { countText } from "@/design/count.ts";
import { Field, FieldControl, TextInput } from "@/design/Field.tsx";
import { Locked, SyncMark } from "@/design/icons.tsx";
import { Pill } from "@/design/Pill.tsx";
import { Card } from "@/features/settings-dialog/parts.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { RemoveProjectDialog } from "@/features/hosts/ProjectRowMenu.tsx";
import type { ProjectView, ReportView, ReviewView, S3Input, TargetKind } from "@/ipc/index.ts";
import type { SyncPreferencesView, SyncStatusView } from "@/ipc/sync.ts";

import type { SyncStore } from "./sync-store.ts";

/** At least this many characters, as the backend checks. */
const MIN_PASSPHRASE = 12;

interface SyncSettingsProps {
  store: SyncStore;
  shell?: Workbench;
  onOpenVault: () => void;
  /** Hears the hosts each accept let through; a connect waiting on one
   * of them closes the dialog and goes ahead. */
  onReviewed?: (hosts: string[]) => void;
}

const noSubscribe = () => () => {};

/** Sets up sync, shows how it went, and lists what other devices changed. */
export function SyncSettings({ store, shell, onOpenVault, onReviewed }: SyncSettingsProps) {
  const { status, reviews, noted } = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState("");
  useEffect(() => {
    void store.refresh().catch((error: unknown) => console.warn("sync status failed", error));
  }, [store]);
  const setup = status?.setup;
  // With no vault yet, the Vault card above offers Create vault; this card
  // only says sync waits for it instead of offering a second way in.
  const vaultStatus = useSyncExternalStore(
    shell?.vault.subscribe ?? noSubscribe,
    () => shell?.vault.getSnapshot().status,
  );
  const noVault = vaultStatus?.exists === false;
  return (
    <section aria-label="Device sync" className="tm-set-cards">
      <Card
        icon={<SyncMark />}
        title="Sync status"
        tip="Keeps hosts, groups and snippets the same on each device, encrypted end to end."
        status={
          !setup ? null : setup.kind === "on" ? (
            <Pill tone="ok">On</Pill>
          ) : setup.kind === "locked" ? (
            noVault ? (
              <Pill>Needs a vault</Pill>
            ) : (
              <Pill tone="warn">Vault locked</Pill>
            )
          ) : (
            <Pill>Not set up</Pill>
          )
        }
      >
        {setup?.kind === "locked" && !noVault ? (
          <Button size="sm" variant="primary" onClick={onOpenVault}>
            Open the vault
          </Button>
        ) : null}
      </Card>
      {status && setup?.kind !== "locked" && (
        <fieldset disabled={saving || status.running} className="mb-3">
          <legend>What syncs on this device</legend>
          {SYNC_OPTIONS.map(([key, label]) => (
            <label key={key} className="flex items-center gap-2">
              <input
                type="checkbox"
                checked={status.preferences[key]}
                onChange={(event) => {
                  const preferences = { ...status.preferences, [key]: event.target.checked };
                  setSaving(true);
                  setSaveError("");
                  void store
                    .preferences(preferences)
                    .catch((error: unknown) => setSaveError(messageOf(error)))
                    .finally(() => setSaving(false));
                }}
              />
              {label}
            </label>
          ))}
          {saveError && <p role="alert">{saveError}</p>}
        </fieldset>
      )}
      {!setup ? (
        <p className="opacity-70">Reading the sync settings…</p>
      ) : // Locked: the card's status says what is missing, and its button opens the vault.
      setup.kind === "locked" ? null : setup.kind === "off" ? (
        <fieldset disabled={saving}>
          <SetUp store={store} />
        </fieldset>
      ) : (
        <Syncing
          store={store}
          shown={setup.shown}
          through={setup.through}
          status={status}
          saving={saving}
        />
      )}
      {setup?.kind === "on" && reviews.length > 0 && (
        <Reviews
          store={store}
          reviews={reviews}
          noted={noted}
          onAccepted={(hosts) => onReviewed?.(hosts)}
        />
      )}
      {shell && setup?.kind === "on" && <WaitingProjects shell={shell} />}
    </section>
  );
}

const SYNC_OPTIONS = [
  ["hosts", "Hosts"],
  ["snippets", "Snippets"],
  ["projects", "Projects"],
  ["settings", "Shared settings"],
  ["credentials", "Individually shared credentials"],
  ["automatic", "Sync automatically"],
] as const satisfies readonly (readonly [keyof SyncPreferencesView, string])[];

function WaitingProjects({ shell }: { shell: Workbench }) {
  const state = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const [removing, setRemoving] = useState<ProjectView>();
  const waiting = state.projects.filter((project) => project.host !== null && !project.hostKnown);
  return (
    <>
      <List title="Waiting for their host">
        {waiting.map((project) => (
          <li key={project.id}>
            {project.name} · {project.path}{" "}
            <Button
              size="sm"
              aria-label={`Remove ${project.name}`}
              onClick={() => setRemoving(project)}
            >
              Remove
            </Button>
          </li>
        ))}
      </List>
      {removing?.host && (
        <RemoveProjectDialog
          shell={shell}
          project={removing}
          host={removing.host}
          onClose={() => setRemoving(undefined)}
          onRemoved={() => setRemoving(undefined)}
        />
      )}
    </>
  );
}

function SetUp({ store }: { store: SyncStore }) {
  const [kind, setKind] = useState<TargetKind>("folder");
  const [address, setAddress] = useState("");
  const [bucket, setBucket] = useState<S3Input>(NO_BUCKET);
  const [passphrase, setPassphrase] = useState("");
  const [confirm, setConfirm] = useState("");
  const [mode, setMode] = useState<"create" | "join">("create");
  const [error, setError] = useState<string | undefined>();
  const [busy, setBusy] = useState(false);
  const [submitted, setSubmitted] = useState(false);
  // Count Unicode code points, matching the backend.
  const short = Array.from(passphrase).length < MIN_PASSPHRASE;
  const mismatch = mode === "create" && passphrase !== confirm;
  const submit = (event: FormEvent) => {
    event.preventDefault();
    setSubmitted(true);
    setError(undefined);
    if (short || mismatch) return;
    setBusy(true);
    const target = kind === "s3" ? { kind, s3: bucket } : { kind, address };
    (mode === "create" ? store.create(target, passphrase) : store.join(target, passphrase))
      .then(() => {
        setSubmitted(false);
        setPassphrase("");
        setConfirm("");
        setBucket(NO_BUCKET);
      })
      .catch((failure: unknown) => setError(messageOf(failure)))
      .finally(() => setBusy(false));
  };
  return (
    <form onSubmit={submit}>
      <p className="mb-3 opacity-80">
        Sync keeps your hosts, groups and snippets the same on each device. Everything is encrypted
        on this device with a key only your passphrase opens; the folder, remote or bucket sees
        ciphertext only. A vault identity syncs only once you share it from the vault.
      </p>
      <fieldset className="mb-3 flex flex-wrap gap-4">
        <legend className="mb-1.5 text-[13px] font-medium text-muted">Sync through</legend>
        {(
          [
            ["folder", "A shared folder"],
            ["git", "A git remote"],
            ["s3", "An S3 bucket"],
          ] as const
        ).map(([value, label]) => (
          <Radio
            key={value}
            label={label}
            name="sync-kind"
            checked={kind === value}
            onChange={() => setKind(value)}
          />
        ))}
      </fieldset>
      {kind === "s3" ? (
        <BucketFields bucket={bucket} onChange={setBucket} />
      ) : (
        <Field
          className="mb-3"
          label={kind === "folder" ? "Folder (Syncthing, Dropbox, a network share)" : "Remote"}
        >
          {(control) => (
            <span className="flex gap-2">
              <TextInput
                {...control}
                value={address}
                onChange={(e) => setAddress(e.target.value)}
                placeholder={
                  kind === "folder" ? "/home/me/Sync/tauminus" : "git@github.com:me/sync.git"
                }
                spellCheck={false}
                autoComplete="off"
              />
              {kind === "folder" && (
                <Button
                  type="button"
                  onClick={() => {
                    store
                      .chooseFolder()
                      .then((path) => {
                        if (path !== null) setAddress(path);
                      })
                      .catch((failure: unknown) => setError(messageOf(failure)));
                  }}
                >
                  Choose…
                </Button>
              )}
            </span>
          )}
        </Field>
      )}
      <fieldset className="mb-3 flex flex-wrap gap-4">
        <legend className="mb-1.5 text-[13px] font-medium text-muted">This device</legend>
        <Radio
          label="Starts a new sync"
          name="sync-mode"
          checked={mode === "create"}
          onChange={() => setMode("create")}
        />
        <Radio
          label="Joins one another device started"
          name="sync-mode"
          checked={mode === "join"}
          onChange={() => setMode("join")}
        />
      </fieldset>
      <Field
        className="mb-3"
        label="Sync passphrase"
        error={submitted && short && `The passphrase needs at least ${MIN_PASSPHRASE} characters`}
      >
        {(control) => (
          <FieldControl icon={<Locked />}>
            <TextInput
              {...control}
              type="password"
              autoComplete={mode === "create" ? "new-password" : "current-password"}
              value={passphrase}
              onChange={(e) => setPassphrase(e.target.value)}
            />
          </FieldControl>
        )}
      </Field>
      {mode === "create" && (
        <Field
          className="mb-3"
          label="Repeat it"
          error={submitted && !short && mismatch && "The passphrases do not match"}
        >
          {(control) => (
            <FieldControl icon={<Locked />}>
              <TextInput
                {...control}
                type="password"
                autoComplete="new-password"
                value={confirm}
                onChange={(e) => setConfirm(e.target.value)}
              />
            </FieldControl>
          )}
        </Field>
      )}
      <p className="mb-3 text-xs opacity-70">
        Every device uses the same passphrase. It is not kept anywhere: lose it, and a new device
        cannot join.
      </p>
      {error && (
        <p role="alert" className="mb-3 text-error">
          {error}
        </p>
      )}
      <button
        type="submit"
        disabled={busy || (kind === "s3" ? !bucketReady(bucket) : address.trim() === "")}
        className="tm-btn tm-btn-primary"
      >
        {busy ? "Working…" : mode === "create" ? "Start syncing" : "Join"}
      </button>
    </form>
  );
}

const THROUGH: Record<TargetKind, string> = {
  folder: "the folder",
  git: "the git remote",
  s3: "the S3 bucket",
};

const NO_BUCKET: S3Input = {
  endpoint: "",
  region: "",
  bucket: "",
  prefix: "",
  keyId: "",
  secret: "",
};

function bucketReady(bucket: S3Input): boolean {
  return [bucket.endpoint, bucket.region, bucket.bucket, bucket.keyId, bucket.secret].every(
    (value) => value.trim() !== "",
  );
}

/** An S3-compatible bucket: AWS, Cloudflare R2, Backblaze B2, MinIO. The
 * secret goes to the vault and never comes back. */
function BucketFields({
  bucket,
  onChange,
}: {
  bucket: S3Input;
  onChange: (bucket: S3Input) => void;
}) {
  const field = (name: keyof S3Input, label: string, placeholder: string, secret = false) => (
    <Field className="mb-3" label={label}>
      {(control) => {
        const input = (
          <TextInput
            {...control}
            type={secret ? "password" : "text"}
            value={bucket[name] ?? ""}
            onChange={(e) => onChange({ ...bucket, [name]: e.target.value })}
            placeholder={placeholder}
            spellCheck={false}
            autoComplete={secret ? "new-password" : "off"}
          />
        );
        return secret ? <FieldControl icon={<Locked />}>{input}</FieldControl> : input;
      }}
    </Field>
  );
  return (
    <>
      {field("endpoint", "Service address", "https://s3.us-east-1.amazonaws.com")}
      <div className="grid grid-cols-2 gap-x-3">
        {field("region", "Region", "us-east-1, or auto for R2")}
        {field("bucket", "Bucket", "my-tauminus-sync")}
      </div>
      {field("prefix", "Folder in the bucket (optional)", "tauminus")}
      <div className="grid grid-cols-2 gap-x-3">
        {field("keyId", "Access key id", "AKIA…")}
        {field("secret", "Secret access key", "", true)}
      </div>
    </>
  );
}

function Syncing({
  store,
  shown,
  through,
  status,
  saving,
}: {
  store: SyncStore;
  shown: string;
  through: TargetKind;
  status: SyncStatusView;
  saving: boolean;
}) {
  const { running, last, offline, conflicts, lastSuccess, device } = status;
  const label = running
    ? "Syncing"
    : offline
      ? "Offline"
      : last?.error
        ? "Error"
        : conflicts.length
          ? "Conflict"
          : status.pending
            ? "Changes pending"
            : lastSuccess !== null
              ? "Up to date"
              : "Ready to sync";
  const [error, setError] = useState<string | undefined>();
  const [busy, setBusy] = useState(false);
  const [leaving, setLeaving] = useState(false);
  const act = (work: () => Promise<void>) => {
    setBusy(true);
    setError(undefined);
    work()
      .catch((failure: unknown) => setError(messageOf(failure)))
      .finally(() => setBusy(false));
  };
  return (
    <div>
      <output>{label}</output>
      {device && <p>This device: {device}</p>}
      {lastSuccess !== null && <p>Last synced {new Date(lastSuccess).toLocaleString()}.</p>}
      <p className="mb-1">
        Sync target · {THROUGH[through]}{" "}
        <code className="font-mono text-xs break-all">{shown}</code>
      </p>
      <LastRun last={last} />
      <List title="Conflicts to resolve">
        {conflicts.map((choice) => {
          const name = conflictField(choice.record, choice.field);
          return (
            <li key={choice.id}>
              <p>{name}</p>
              {choice.held && (
                <p>Held for review. This device keeps its current value until you choose.</p>
              )}
              <p>
                This device: {visible(choice.local)} · {visible(choice.device)}:{" "}
                {visible(choice.remote)}
              </p>
              <Button
                type="button"
                aria-label={`Keep this device for ${name}`}
                disabled={busy || running}
                onClick={() => act(() => store.resolve(choice.id, false))}
              >
                Keep this device
              </Button>
              <Button
                type="button"
                aria-label={`Use ${visible(choice.device)} for ${name}`}
                disabled={busy || running}
                onClick={() => act(() => store.resolve(choice.id, true))}
              >
                Use {visible(choice.device)}
              </Button>
            </li>
          );
        })}
      </List>
      {error && (
        <p role="alert" className="mb-3 text-error">
          {error}
        </p>
      )}
      <div className="flex flex-wrap gap-2">
        <button
          type="button"
          className="tm-btn tm-btn-primary"
          disabled={saving || busy || running}
          onClick={() => act(() => store.now())}
        >
          {running ? "Syncing…" : offline || last?.error ? "Retry" : "Sync now"}
        </button>
        {leaving ? (
          <>
            <button
              type="button"
              className="tm-btn tm-btn-danger"
              disabled={busy}
              onClick={() => act(() => store.leave())}
            >
              Stop syncing here
            </button>
            <button type="button" className="tm-btn" onClick={() => setLeaving(false)}>
              Keep syncing
            </button>
          </>
        ) : (
          <button type="button" className="tm-btn" disabled={busy} onClick={() => setLeaving(true)}>
            Stop syncing on this device…
          </button>
        )}
      </div>
      {leaving && (
        <p className="mt-2 text-xs opacity-70">
          This device keeps its local data. Other devices can continue to sync.
        </p>
      )}
    </div>
  );
}

function LastRun({ last }: { last: ReportView | null }) {
  if (!last) {
    return <p className="mb-3 text-sm opacity-70">Not synced since this window opened.</p>;
  }
  const at = new Date(last.at ?? 0).toLocaleString();
  return (
    <div className="mb-3 text-sm">
      {last.error !== null && (
        <p role="alert" className="text-error" data-testid="sync-last">
          The sync at {at} failed: {last.error}
        </p>
      )}
      <List title="Changed on both devices: the later change was kept">
        {last.clashes.map((clash) => (
          <li key={`${clash.record}\u0000${clash.field}`}>
            {clash.record}, {clash.field}: kept <code className="font-mono">{clash.kept}</code>,
            lost <code className="font-mono">{clash.lost}</code>
          </li>
        ))}
      </List>
      <List title="Moved to keep the lists valid">
        {last.repairs.map((repair) => (
          <li key={repair}>{repair}</li>
        ))}
      </List>
      <List title="Notices">
        {last.notices.map((notice) => (
          <li key={notice}>{notice}</li>
        ))}
      </List>
    </div>
  );
}

function List({ title, children }: { title: string; children: ReactNode[] }) {
  if (children.length === 0) return null;
  return (
    <section className="mt-2">
      <h3 className="text-[13px] font-medium text-muted">{title}</h3>
      <ul className="list-disc pl-5">{children}</ul>
    </section>
  );
}

/** Text another device wrote, with what a screen would hide shown: format
 * characters (bidi overrides, zero-width) as `\u{…}` escapes, and the
 * returns startup text types as line breaks. */
export function visible(text: string): string {
  return text
    .replaceAll("\r", "\n")
    .replaceAll(/[\p{Cf}\p{Co}\u2028\u2029]/gu, (c) => `\\u{${c.codePointAt(0)?.toString(16)}}`);
}

function conflictField(record: string, field: string): string {
  const words = visible(field)
    .replaceAll(/[._-]/g, " ")
    .replaceAll(/([a-z])([A-Z])/g, "$1 $2");
  const name = words.charAt(0).toUpperCase() + words.slice(1);
  if (record === "setting:app") return `${name} (app settings)`;
  const hostPrefix = "setting:host/";
  if (record.startsWith(hostPrefix))
    return `${name} (host ${visible(record.slice(hostPrefix.length))})`;
  return `${name} (${visible(record).replace(":", " ")})`;
}

function Reviews({
  store,
  reviews,
  noted,
  onAccepted,
}: {
  store: SyncStore;
  reviews: readonly ReviewView[];
  noted: number;
  onAccepted: (hosts: string[]) => void;
}) {
  const [error, setError] = useState<string | undefined>();
  const accept = (shown: readonly ReviewView[]) => {
    setError(undefined);
    store
      .accept(shown)
      .then((stale) => {
        const changed = shown.filter((r) => stale.includes(r.host));
        if (changed.length > 0) {
          const labels = changed.map((r) => visible(r.label)).join(", ");
          setError(`Changed again since shown; check once more: ${labels}`);
        }
        onAccepted(shown.filter((r) => !stale.includes(r.host)).map((r) => r.host));
      })
      .catch((failure: unknown) => setError(messageOf(failure)));
  };
  return (
    <section className="mt-4 border-t border-line pt-3" aria-label="Changes to review">
      <h3 className="mb-1 font-medium">Changes from other devices</h3>
      <p className="mb-3 text-sm opacity-80">
        Another device changed these hosts and vault identities. Check what each now does; it is not
        used until you accept it.
        {noted > reviews.length && ` Showing the first ${reviews.length} of up to ${noted}.`}
      </p>
      {error && (
        <p role="alert" className="mb-3 text-error">
          {error}
        </p>
      )}
      {reviews.map((review) => (
        <article
          key={review.host}
          className="mb-3 rounded-md border border-line p-3"
          aria-label={visible(review.label)}
        >
          <h4 className="mb-2 font-medium">
            {visible(review.label)}{" "}
            <span className="text-xs font-normal opacity-70">
              {review.host.startsWith("identity:") ? "identity, " : ""}
              {review.new ? "new from another device" : "changed on another device"}
            </span>
          </h4>
          <table className="mb-2 w-full text-xs">
            <tbody>
              {review.lines.map((line) => (
                <tr
                  key={`${line.level}\u0000${line.place}\u0000${line.field}`}
                  className="align-top"
                >
                  <td className="pr-2 whitespace-nowrap opacity-70">
                    {line.level !== 0
                      ? `group ${visible(line.place)}`
                      : line.place === "identity" && line.field.startsWith("identity")
                        ? "vault"
                        : "host"}
                  </td>
                  <td className="pr-2 whitespace-nowrap">{line.field}</td>
                  <td className="font-mono break-all">{visible(line.value)}</td>
                </tr>
              ))}
            </tbody>
          </table>
          {review.startup !== "" && (
            <>
              <p className="text-xs opacity-70">
                {`Typed into each new shell (${countText(review.startup.split("\r").length - 1, "line")}):`}
              </p>
              <pre className="mb-2 max-h-40 overflow-auto rounded bg-surface-1 p-2 font-mono text-xs whitespace-pre-wrap">
                {visible(review.startup)}
              </pre>
            </>
          )}
          <button type="button" className="tm-btn tm-btn-primary" onClick={() => accept([review])}>
            Accept {visible(review.label)}
          </button>
        </article>
      ))}
      {reviews.length > 1 && (
        <button type="button" className="tm-btn" onClick={() => accept(reviews)}>
          Accept the {reviews.length} shown
        </button>
      )}
    </section>
  );
}
