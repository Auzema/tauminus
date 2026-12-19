// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Field, FieldControl, TextInput, Textarea } from "@/design/Field.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Button } from "@/design/Button.tsx";
import { Select } from "@/design/Select.tsx";
import {
  Check,
  ChevronRight,
  KeyMark,
  Locked,
  Plus,
  Settings as SettingsIcon,
  Upload,
} from "@/design/icons.tsx";
import { useDialogBack, type DialogBackRef } from "@/design/dialog-back.ts";
import {
  type FormEvent,
  type ReactNode,
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import type { Workbench } from "@/app/workbench.ts";
import { KnownHosts } from "./KnownHosts.tsx";
import { IdentityDetails, keyType, Fingerprint } from "./IdentityDetails.tsx";
import { indexAssignments } from "./assignments.ts";
import type { KeyTools } from "./PublicKey.tsx";
import type {
  HostView,
  IdentityView,
  KeyKindSpec,
  SecretRefSpec,
  SecretRefsSpec,
} from "@/ipc/index.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";

import {
  addsReferences,
  hasReferences,
  managerName,
  sameReferences,
  setReferences,
  type Slot,
  vaultBeside,
} from "./references.ts";
import { SlotSource } from "./SlotSource.tsx";
import { Info } from "./Info.tsx";
import "./vault.css";
import type { VaultStore } from "./vault-store.ts";

/** Moves focus to `ref` once, when its view appears. */
function useInitialFocus(ref: React.RefObject<HTMLElement | null>) {
  useEffect(() => {
    ref.current?.focus();
  }, [ref]);
}

/** Auto-lock choices, in minutes. */
const IDLE_CHOICES = [1, 5, 15, 30, 60, 240, 1440];

/** The local vault and known SSH hosts, within Host tools. */
export function KeysPage({
  shell,
  host,
  backRef,
  compact = false,
  initialTab = "Identities",
}: {
  shell: Workbench;
  host: HostView | undefined;
  backRef?: DialogBackRef;
  compact?: boolean;
  initialTab?: "Identities" | "Known hosts" | undefined;
}) {
  const store = shell.vault;
  const { status, identities } = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const { view, status: hostStatus } = useSyncExternalStore(
    shell.hosts.subscribe,
    shell.hosts.getSnapshot,
  );
  const [tab, setTab] = useState<string>(initialTab);
  const [error, setError] = useState<string>();
  useEffect(() => {
    void store.refresh().catch((e) => setError(messageOf(e)));
  }, [store]);
  const tools: KeyTools = {
    hosts: view.hosts,
    groups: view.groups,
    host,
    shell,
    copy: (text) => shell.terminalTools.copyText(text),
  };
  const state = !status
    ? undefined
    : !status.exists
      ? ({ key: "none", label: "Not set up" } as const)
      : status.unlocked
        ? ({ key: "unlocked", label: "Unlocked" } as const)
        : ({ key: "locked", label: "Locked" } as const);
  return (
    <div className="tm-keys">
      <div className="tm-keys-head">
        <h3>Keys &amp; vaults</h3>
        <fieldset className="tm-ht-tabs" aria-label="Keys view">
          {["Identities", "Known hosts"].map((item) => (
            <button
              key={item}
              type="button"
              aria-pressed={tab === item}
              onClick={() => setTab(item)}
            >
              {item}
            </button>
          ))}
        </fieldset>
      </div>
      {tab === "Known hosts" ? (
        <KnownHosts store={store} />
      ) : (
        <section className="tm-vault" aria-label="Personal vault">
          <header>
            {status?.unlocked ? <KeyMark /> : <Locked />}
            <strong>Personal vault</strong>
            <span className="tm-vault-scope">This device</span>
            {state ? (
              <span className="tm-vault-st" data-state={state.key}>
                {state.label}
              </span>
            ) : (
              <span className="tm-vault-st" data-state="none">
                Loading
              </span>
            )}
            {status?.unlocked && (
              <Button
                size="sm"
                icon={<Locked />}
                onClick={() => void store.lock().catch((e) => setError(messageOf(e)))}
              >
                Lock
              </Button>
            )}
          </header>
          {!status ? (
            <p className="tm-keys-hint">Reading the vault…</p>
          ) : !status.exists ? (
            <SetUp store={store} onDone={() => shell.hostActions.vaultUnlocked()} />
          ) : !status.unlocked ? (
            <Unlock
              store={store}
              keychain={
                status.keychain.kind !== "on" ||
                (status.keychain.presence && status.presence.unavailable !== null)
                  ? undefined
                  : status.keychain.presence
                    ? "Unlock with " + status.presence.name
                    : "Unlock with the system keychain"
              }
              onDone={() => shell.hostActions.vaultUnlocked()}
            />
          ) : (
            <Unlocked
              compact={compact}
              backRef={backRef}
              store={store}
              identities={identities}
              tools={tools}
              hostsReady={hostStatus === "ready"}
            />
          )}
        </section>
      )}
      <Problem text={error} />
    </div>
  );
}

function SetUp({ store, onDone }: { store: VaultStore; onDone: (() => void) | undefined }) {
  const [password, setPassword] = useState("");
  const [confirm, setConfirm] = useState("");
  const [error, setError] = useState<string | undefined>();
  const [submitted, setSubmitted] = useState(false);
  const mismatch = submitted && password !== confirm;
  const first = useRef<HTMLInputElement>(null);
  useInitialFocus(first);
  const submit = (event: FormEvent) => {
    event.preventDefault();
    setError(undefined);
    setSubmitted(true);
    if (password !== confirm) return;
    store
      .create(password)
      .then(() => {
        setPassword("");
        setConfirm("");
        onDone?.();
      })
      .catch((failure: unknown) => setError(messageOf(failure)));
  };
  return (
    <form className="tm-keys-form" onSubmit={submit}>
      <p className="tm-keys-hint">
        One master password encrypts every password and key.{" "}
        <Info
          label="Why it matters"
          text="Nobody, Tauminus included, can open the vault without it, so choose one you will remember."
        />
      </p>
      <div className="tm-keys-row">
        <Field label="Master password">
          {(field) => (
            <FieldControl icon={<Locked />}>
              <TextInput
                {...field}
                type="password"
                autoComplete="new-password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                ref={first}
              />
            </FieldControl>
          )}
        </Field>
        <Field label="Repeat it" error={mismatch && "The passwords do not match"}>
          {(field) => (
            <FieldControl icon={<Locked />}>
              <TextInput
                {...field}
                type="password"
                autoComplete="new-password"
                value={confirm}
                onChange={(e) => setConfirm(e.target.value)}
              />
            </FieldControl>
          )}
        </Field>
      </div>
      <Problem text={error} />
      <div className="tm-keys-actions">
        <Submit icon={<Locked />}>Create vault</Submit>
      </div>
    </form>
  );
}

function Unlock({
  store,
  keychain,
  onDone,
}: {
  store: VaultStore;
  /** The keychain button's label, when the keychain unlocks the vault. */
  keychain: string | undefined;
  onDone: (() => void) | undefined;
}) {
  const errorId = useId();
  const [password, setPassword] = useState("");
  const [error, setError] = useState<string | undefined>();
  // A system prompt is open: one at a time.
  const [asking, setAsking] = useState(false);
  const first = useRef<HTMLInputElement>(null);
  useInitialFocus(first);
  const unlocked = () => {
    setPassword("");
    onDone?.();
  };
  const submit = (event: FormEvent) => {
    event.preventDefault();
    store
      .unlock(password)
      .then(unlocked)
      .catch((failure: unknown) => setError(messageOf(failure)));
  };
  return (
    <form className="tm-keys-form" onSubmit={submit}>
      <div className="tm-keys-row">
        <Field label="Master password">
          {(field) => (
            <FieldControl icon={<Locked />}>
              <TextInput
                {...field}
                type="password"
                aria-invalid={Boolean(error)}
                aria-describedby={error ? errorId : undefined}
                autoComplete="current-password"
                value={password}
                onChange={(e) => setPassword(e.target.value)}
                ref={first}
              />
            </FieldControl>
          )}
        </Field>
        <Submit icon={<KeyMark />}>Unlock</Submit>
        {keychain && (
          <Button
            disabled={asking}
            onClick={() => {
              setAsking(true);
              store
                .unlockWithKeychain()
                .then(unlocked)
                .catch((failure: unknown) => setError(messageOf(failure)))
                .finally(() => setAsking(false));
            }}
          >
            {keychain}
          </Button>
        )}
      </div>
      {error && (
        <p className="tm-keys-error" role="alert" id={errorId}>
          {error}
        </p>
      )}
    </form>
  );
}

function Unlocked({
  compact,
  backRef,
  store,
  identities,
  tools,
  hostsReady,
}: {
  store: VaultStore;
  identities: readonly IdentityView[];
  tools: KeyTools;
  hostsReady: boolean;
  compact: boolean;
  backRef?: DialogBackRef | undefined;
}) {
  const [edit, setEdit] = useState<"generate" | "import" | "edit">();
  const [selected, setSelected] = useState<string>();
  const { hosts, groups, shell } = tools;
  const connectionIdentity = useSyncExternalStore(
    shell.settings.subscribeIdentities,
    shell.settings.getIdentityLookup,
  );
  const assignments = useMemo(() => {
    if (!hostsReady) return undefined;
    const index = indexAssignments(hosts, groups, connectionIdentity);
    return index.complete ? index : undefined;
  }, [hostsReady, hosts, groups, connectionIdentity]);
  const identity = identities.find((item) => item.id === selected);
  const { status } = useSyncExternalStore(store.subscribe, store.getSnapshot);
  useDialogBack(
    backRef,
    edit ? () => setEdit(undefined) : identity ? () => setSelected(undefined) : undefined,
  );
  if (edit)
    return (
      <IdentityForm
        compact={compact}
        onBack={() => setEdit(undefined)}
        store={store}
        identity={edit === "edit" ? identity : undefined}
        initialSource={edit === "generate" ? "ed25519" : "paste"}
        onDone={() => {
          setEdit(undefined);
          setSelected(undefined);
        }}
      />
    );
  if (identity)
    return (
      <IdentityDetails
        identity={identity}
        assignments={assignments}
        tools={tools}
        store={store}
        onBack={() => setSelected(undefined)}
        onEdit={() => setEdit("edit")}
      />
    );
  return (
    <>
      <div className="tm-keys-head">
        <h4>Identities</h4>
        <div className="tm-keys-actions">
          <Button icon={<Upload />} onClick={() => setEdit("import")}>
            Import key
          </Button>
          <Button variant="primary" icon={<Plus />} onClick={() => setEdit("generate")}>
            Generate key
          </Button>
        </div>
      </div>
      {identities.length === 0 ? (
        <div className="tm-keys-empty">
          <KeyMark />
          <span>No identities in Personal vault.</span>
        </div>
      ) : (
        <ul aria-label="Identities" className="tm-keys-rows">
          {identities.map((item) => {
            const used = assignments?.labelsByIdentity.get(item.id)?.join(", ");
            return (
              <li key={item.id}>
                <button
                  className="tm-keys-rowbtn"
                  type="button"
                  onClick={() => setSelected(item.id)}
                >
                  <KeyMark />
                  <span>
                    <strong>{item.name}</strong>
                    <small>
                      {[
                        keyType(item),
                        item.user,
                        held("password", item.hasPassword, item.references.password),
                        held("key", item.hasKey, item.references.privateKey),
                        held("passphrase", false, item.references.passphrase),
                        item.sync ? "shared through sync" : undefined,
                        item.deviceOnly ? "agent token, this device only" : undefined,
                        assignments ? used || "Not used" : "Host assignments unavailable",
                      ]
                        .filter(Boolean)
                        .join(" \u00b7 ")}
                    </small>
                  </span>
                  {item.publicKey && (
                    <code className="tm-keys-chip">
                      <Fingerprint line={item.publicKey} short />
                    </code>
                  )}
                  <ChevronRight />
                </button>
              </li>
            );
          })}
        </ul>
      )}
      {status && <Settings store={store} status={status} />}
    </>
  );
}

/** "password", or where a password manager holds it. */
function held(what: string, has: boolean, reference: SecretRefSpec | null | undefined) {
  if (reference) return `${what} from ${managerName(reference.manager)}`;
  return has ? what : undefined;
}

/** Where the identity's key comes from on save. */
const KEY_SOURCES: readonly { value: "paste" | KeyKindSpec; label: string }[] = [
  { value: "paste", label: "Paste an OpenSSH private key" },
  { value: "ed25519", label: "Generate Ed25519" },
  { value: "ecdsa-p256", label: "Generate ECDSA P-256" },
  { value: "ecdsa-p384", label: "Generate ECDSA P-384" },
  { value: "ecdsa-p521", label: "Generate ECDSA P-521" },
  { value: "rsa3072", label: "Generate RSA 3072" },
  { value: "rsa4096", label: "Generate RSA 4096" },
];

function IdentityForm({
  compact,
  onBack,
  store,
  identity,
  initialSource,
  onDone,
}: {
  store: VaultStore;
  identity: IdentityView | undefined;
  compact: boolean;
  onBack: () => void;
  initialSource: "paste" | KeyKindSpec;
  onDone: () => void;
}) {
  const formId = useId();
  const [origin] = useState(
    () => document.querySelector<HTMLDialogElement>("dialog:modal") ?? undefined,
  );
  const [modified, setModified] = useState(false);
  const [source, setSource] = useState<"paste" | KeyKindSpec>(initialSource);
  const [saving, setSaving] = useState(false);
  const [name, setName] = useState(identity?.name ?? "");
  const [user, setUser] = useState(identity?.user ?? "");
  const [password, setPassword] = useState("");
  const [privateKey, setPrivateKey] = useState("");
  const [certificate, setCertificate] = useState("");
  const [passphrase, setPassphrase] = useState("");
  const [removePassword, setRemovePassword] = useState(false);
  const [removeKey, setRemoveKey] = useState(false);
  const [shared, setShared] = useState(identity?.sync ?? false);
  const [refs, setRefs] = useState<SecretRefsSpec>(setReferences(identity?.references ?? {}));
  const [error, setError] = useState<string | undefined>();
  const first = useRef<HTMLInputElement>(null);
  useInitialFocus(first);
  const was = setReferences(identity?.references ?? {});
  // What the vault itself holds; a password manager's slot is not stored here.
  const storedPassword = Boolean(identity?.hasPassword) && !was.password;
  const storedKey = Boolean(identity?.hasKey) && !was.privateKey;
  const reference = (slot: Slot) => (next: SecretRefSpec | null) =>
    setRefs((now) => setReferences({ ...now, [slot]: next }));
  // Removing the key wins over a generate choice left in the select.
  const generate = removeKey || refs.privateKey || source === "paste" ? null : source;
  // A removed or generated key has no passphrase, from here or a manager.
  // The remove box only counts while the key is kept here.
  const keyGone = (removeKey && !refs.privateKey) || generate !== null;
  const sent = keyGone ? setReferences({ ...refs, passphrase: null }) : refs;
  const reads = hasReferences(sent);
  // A record that held a copied agent token never syncs; the vault refuses it too.
  const deviceOnly = identity?.deviceOnly ?? false;
  const changed = !sameReferences(sent, was);
  const submit = (event: FormEvent) => {
    event.preventDefault();
    setError(undefined);
    setSaving(true);
    store
      .saveIdentity({
        generate,
        certificate:
          !keyGone && !refs.privateKey && privateKey.trim() && certificate.trim()
            ? certificate.trim()
            : null,
        id: identity?.id ?? null,
        name,
        user: user || null,
        // Blank keeps what is stored, "" removes it; the fields never show
        // a stored secret. A slot a password manager holds sends neither.
        password: refs.password ? null : removePassword ? "" : password || null,
        privateKey: refs.privateKey ? null : removeKey ? "" : privateKey || null,
        passphrase: refs.passphrase ? null : removeKey ? "" : passphrase || null,
        // Unchanged references are left out, so saving asks nothing.
        references: changed ? sent : null,
        sync: shared && !reads && !deviceOnly,
      })
      .then(onDone)
      .catch((failure: unknown) => setError(messageOf(failure)))
      .finally(() => setSaving(false));
  };
  const syncNote = deviceOnly
    ? "It held an agent token copied to a host. Agent tokens never sync, so it stays on this device."
    : reads
      ? identity?.sync
        ? "It reads a password manager, so it stops syncing. The other devices keep the password and key they already have: change them on the target."
        : "It reads a password manager, so it stays on this device. Other devices sign in to the manager themselves."
      : shared
        ? "Its password and key go to every device that syncs, sealed with the sync key. Stopping later does not take them back from the other devices or the target: change the password and key then."
        : "Kept on this device only. Hosts that use it still sync, and log in elsewhere only where this identity is too.";
  const form = (
    <form
      id={formId}
      onChange={() => setModified(true)}
      onSubmit={submit}
      aria-label={identity ? `Edit ${identity.name}` : "New identity"}
      className="tm-keys-form"
    >
      <div className="tm-keys-row">
        <Field label="Name">
          {(field) => (
            <TextInput
              {...field}
              required
              value={name}
              onChange={(e) => setName(e.target.value)}
              ref={first}
            />
          )}
        </Field>
        <Field label="User">
          {(field) => (
            <TextInput
              {...field}
              value={user}
              onChange={(e) => setUser(e.target.value)}
              spellCheck={false}
              placeholder="Optional"
            />
          )}
        </Field>
      </div>
      <SlotSource
        label="Password"
        slot="password"
        reference={refs.password}
        like={vaultBeside(refs, "password")}
        onChange={reference("password")}
      >
        <Field label="Password">
          {(field) => (
            <FieldControl icon={<Locked />}>
              <TextInput
                {...field}
                type="password"
                autoComplete="off"
                value={password}
                placeholder={storedPassword ? "Stored · type to replace" : undefined}
                onChange={(e) => setPassword(e.target.value)}
                disabled={removePassword}
              />
            </FieldControl>
          )}
        </Field>
        {storedPassword && (
          <Remove checked={removePassword} onChange={setRemovePassword}>
            Remove the stored password
          </Remove>
        )}
      </SlotSource>
      <SlotSource
        label="Private key"
        slot="privateKey"
        reference={refs.privateKey}
        like={vaultBeside(refs, "privateKey")}
        onChange={reference("privateKey")}
      >
        <Field label="Key">
          {(field) => (
            <Select
              {...field}
              value={source}
              disabled={removeKey}
              options={KEY_SOURCES.map(({ value, label }) => ({
                value,
                label:
                  storedKey && value !== "paste" ? `${label}, replacing the stored one` : label,
              }))}
              onChange={(value) => {
                const chosen = KEY_SOURCES.find((k) => k.value === value);
                if (chosen) {
                  setSource(chosen.value);
                  setModified(true);
                }
              }}
            />
          )}
        </Field>
        {source === "paste" && (
          <Field label="Private key">
            {(field) => (
              <Textarea
                {...field}
                value={privateKey}
                onChange={(e) => setPrivateKey(e.target.value)}
                disabled={removeKey}
                rows={3}
                spellCheck={false}
                placeholder={
                  storedKey ? "Stored · paste to replace" : "-----BEGIN OPENSSH PRIVATE KEY-----"
                }
                className="tm-keys-mono"
              />
            )}
          </Field>
        )}
        {source === "paste" && !removeKey && privateKey.trim() && (
          <Field label="Certificate">
            {(field) => (
              <Textarea
                {...field}
                rows={2}
                value={certificate}
                onChange={(e) => setCertificate(e.target.value)}
                placeholder="Optional OpenSSH user certificate"
                className="tm-keys-mono"
                spellCheck={false}
              />
            )}
          </Field>
        )}
        {storedKey && (
          <Remove checked={removeKey} onChange={setRemoveKey}>
            Remove the stored key and its passphrase
          </Remove>
        )}
      </SlotSource>
      {!keyGone && (source === "paste" || refs.privateKey) && (
        <SlotSource
          label="Key passphrase"
          slot="passphrase"
          reference={refs.passphrase}
          like={vaultBeside(refs, "passphrase")}
          onChange={reference("passphrase")}
        >
          <Field label="Key passphrase">
            {(field) => (
              <FieldControl icon={<Locked />}>
                <TextInput
                  {...field}
                  type="password"
                  autoComplete="off"
                  value={passphrase}
                  onChange={(e) => setPassphrase(e.target.value)}
                />
              </FieldControl>
            )}
          </Field>
        </SlotSource>
      )}
      <span className="tm-keys-check">
        <label className="tm-keys-check">
          <input
            type="checkbox"
            className="tm-checkbox"
            checked={shared && !reads && !deviceOnly}
            disabled={reads || deviceOnly}
            onChange={(e) => setShared(e.target.checked)}
          />
          Share through sync
        </label>
        <Info label="Sharing details" text={syncNote} />
      </span>
      {addsReferences(sent, was) && (
        <p className="tm-keys-hint">
          Saving asks to allow each new password manager reference.{" "}
          <Info
            label="Reference details"
            text="A system dialog asks you to allow each new reference. Tauminus reads it only when a host asks for that secret, and keeps no copy."
          />
        </p>
      )}
      <Problem text={error} />
      {!compact && (
        <div className="tm-keys-actions">
          <Button onClick={onDone}>Cancel</Button>
          <Submit disabled={saving} icon={generate ? <KeyMark /> : <Check />}>
            {saving && generate ? "Generating…" : "Save"}
          </Submit>
        </div>
      )}
    </form>
  );
  return compact ? (
    <Dialog
      title={identity ? `Edit ${identity.name}` : "New identity"}
      portalRoot={origin}
      dirty={modified}
      dismissBlocked={saving ? "Saving identity" : undefined}
      onClose={onBack}
      footer={
        <>
          <Button disabled={saving} onClick={onBack}>
            Cancel
          </Button>
          <Button variant="primary" type="submit" form={formId} busy={saving}>
            {saving && generate ? "Generating…" : "Save"}
          </Button>
        </>
      }
    >
      {form}
    </Dialog>
  ) : (
    form
  );
}

function Settings({
  store,
  status,
}: {
  store: VaultStore;
  status: NonNullable<ReturnType<VaultStore["getSnapshot"]>["status"]>;
}) {
  const [error, setError] = useState<string | undefined>();
  const [current, setCurrent] = useState("");
  const [next, setNext] = useState("");
  const [changed, setChanged] = useState<string | undefined>();
  const [enabling, setEnabling] = useState(false);
  const [confirmPassword, setConfirmPassword] = useState("");
  // A system prompt for the presence setting is open: one at a time.
  const [asking, setAsking] = useState(false);
  const keychain = status.keychain;
  const report = (failure: unknown) => setError(messageOf(failure));
  // Each action starts with no message left over from the one before.
  const begin = () => {
    setError(undefined);
    setChanged(undefined);
  };
  return (
    <details className="tm-keys-settings">
      <summary>
        <SettingsIcon />
        Settings
      </summary>
      <div className="tm-keys-form">
        <Field label="Lock after this long unused">
          {(field) => (
            <Select
              {...field}
              value={String(status.idleMinutes)}
              options={Array.from(new Set([...IDLE_CHOICES, status.idleMinutes]))
                .toSorted((a, b) => a - b)
                .map((minutes) => ({
                  value: String(minutes),
                  label: minutes % 60 !== 0 ? `${minutes} min` : `${minutes / 60} h`,
                }))}
              onChange={(value) => {
                begin();
                store.setIdle(Number(value)).catch(report);
              }}
            />
          )}
        </Field>
        <span className="tm-keys-check">
          <label className="tm-keys-check">
            <input
              type="checkbox"
              className="tm-checkbox"
              checked={keychain.kind === "on" || enabling}
              disabled={keychain.kind === "unavailable"}
              onChange={(e) => {
                if (e.target.checked) {
                  // From then on the vault opens without the password, so ask
                  // for it first.
                  setEnabling(true);
                  return;
                }
                if (enabling) {
                  setEnabling(false);
                  return;
                }
                begin();
                store.setKeychain(false).catch(report);
              }}
            />
            <span>Let the system keychain unlock the vault</span>
          </label>
          <Info
            label="Keychain details"
            text={
              keychain.kind === "unavailable"
                ? `Unavailable: ${keychain.reason}`
                : "Anyone who can open your keychain can then open the vault."
            }
          />
        </span>
        {enabling && (
          <div className="tm-keys-row">
            <Field label="Master password, to turn this on">
              {(field) => (
                <FieldControl icon={<Locked />}>
                  <TextInput
                    {...field}
                    type="password"
                    autoComplete="current-password"
                    value={confirmPassword}
                    onChange={(e) => setConfirmPassword(e.target.value)}
                  />
                </FieldControl>
              )}
            </Field>
            <Button
              variant="primary"
              onClick={() => {
                begin();
                store
                  .setKeychain(true, confirmPassword)
                  .then(() => {
                    setEnabling(false);
                    setConfirmPassword("");
                  })
                  .catch((failure: unknown) => {
                    setEnabling(false);
                    report(failure);
                  });
              }}
            >
              Turn on
            </Button>
          </div>
        )}
        {keychain.kind === "on" && (
          <span className="tm-keys-check">
            <label className="tm-keys-check">
              <input
                type="checkbox"
                className="tm-checkbox"
                checked={keychain.presence}
                disabled={asking || status.presence.unavailable !== null}
                onChange={(e) => {
                  begin();
                  setAsking(true);
                  store
                    .setPresence(e.target.checked)
                    .catch(report)
                    .finally(() => setAsking(false));
                }}
              />
              <span>Ask for {status.presence.name} before the keychain unlocks the vault</span>
            </label>
            <Info
              label={`${status.presence.name} details`}
              text={
                status.presence.unavailable === null
                  ? `${status.presence.name} confirms it is you before Tauminus uses its keychain key. Other programs running as you can still read that key.`
                  : keychain.presence
                    ? `Unavailable: ${status.presence.unavailable}. Turn the keychain off to remove this check; the master password still unlocks.`
                    : `Unavailable: ${status.presence.unavailable}`
              }
            />
          </span>
        )}
        <form
          className="tm-keys-form"
          onSubmit={(event) => {
            event.preventDefault();
            begin();
            store
              .changePassword(current, next)
              .then((keychainOff) => {
                setCurrent("");
                setNext("");
                setChanged(
                  keychainOff === null
                    ? "The master password changed."
                    : `The master password changed. The system keychain was turned off: ${keychainOff}`,
                );
              })
              .catch(report);
          }}
        >
          <div className="tm-keys-row">
            <Field label="Current master password">
              {(field) => (
                <FieldControl icon={<Locked />}>
                  <TextInput
                    {...field}
                    type="password"
                    autoComplete="current-password"
                    value={current}
                    onChange={(e) => setCurrent(e.target.value)}
                  />
                </FieldControl>
              )}
            </Field>
            <Field label="New master password">
              {(field) => (
                <FieldControl icon={<Locked />}>
                  <TextInput
                    {...field}
                    type="password"
                    autoComplete="new-password"
                    value={next}
                    onChange={(e) => setNext(e.target.value)}
                  />
                </FieldControl>
              )}
            </Field>
          </div>
          {changed && <output className="tm-keys-done">{changed}</output>}
          <Problem text={error} />
          <div className="tm-keys-actions">
            <Submit icon={<KeyMark />}>Change password</Submit>
          </div>
        </form>
      </div>
    </details>
  );
}

function Remove({
  checked,
  onChange,
  children,
}: {
  checked: boolean;
  onChange: (next: boolean) => void;
  children: ReactNode;
}) {
  return (
    <label className="tm-keys-check">
      <input
        type="checkbox"
        className="tm-checkbox"
        checked={checked}
        onChange={(e) => onChange(e.target.checked)}
      />
      <span>{children}</span>
    </label>
  );
}

function Problem({ text }: { text: string | undefined }) {
  return text ? (
    <p role="alert" className="tm-keys-error">
      {text}
    </p>
  ) : null;
}

function Submit({
  children,
  disabled,
  icon,
}: {
  children: ReactNode;
  disabled?: boolean;
  icon?: ReactNode;
}) {
  return (
    <Button type="submit" variant="primary" disabled={disabled ?? false} icon={icon}>
      {children}
    </Button>
  );
}
