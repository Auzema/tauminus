// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Dialog } from "@/design/Dialog.tsx";
import { Button } from "@/design/Button.tsx";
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
import { VaultBackup } from "./VaultBackup.tsx";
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
import type { VaultStore } from "./vault-store.ts";

/** Moves focus to `ref` once, when its view appears. */
function useInitialFocus(ref: React.RefObject<HTMLElement | null>) {
  useEffect(() => {
    ref.current?.focus();
  }, [ref]);
}

const FIELD = "tm-input";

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
  return (
    <div className="tm-keys">
      <h3>Keys &amp; vaults</h3>
      <div className="flex gap-2">
        {["Identities", "Known hosts"].map((item) => (
          <button
            key={item}
            type="button"
            className="tm-btn tm-btn-sm"
            aria-pressed={tab === item}
            onClick={() => setTab(item)}
          >
            {item}
          </button>
        ))}
      </div>
      {tab === "Known hosts" ? (
        <KnownHosts store={store} />
      ) : (
        <section className="tm-vault-card" aria-label="Personal vault">
          <header>
            <strong>Personal vault</strong>
            <span>This device</span>
            <strong>
              {status?.exists
                ? status.unlocked
                  ? "Unlocked"
                  : "Locked"
                : status
                  ? "Not set up"
                  : "Loading"}
            </strong>
            {status?.unlocked && (
              <button
                type="button"
                className="tm-btn tm-btn-sm"
                onClick={() => void store.lock().catch((e) => setError(messageOf(e)))}
              >
                Lock
              </button>
            )}
          </header>
          {!status ? (
            <p>Reading the vault...</p>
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
          {status && <VaultBackup store={store} exists={status.exists} />}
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
  const first = useRef<HTMLInputElement>(null);
  useInitialFocus(first);
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (password !== confirm) {
      setError("The passwords do not match");
      return;
    }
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
    <form onSubmit={submit}>
      <p className="mb-3 opacity-80">
        The vault keeps passwords and keys encrypted with a master password. Nobody, Tauminus
        included, can open it without that password, so choose one you will remember.
      </p>
      <Field label="Master password">
        <input
          type="password"
          autoComplete="new-password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          className={FIELD}
          ref={first}
        />
      </Field>
      <Field label="Repeat it">
        <input
          type="password"
          autoComplete="new-password"
          value={confirm}
          onChange={(e) => setConfirm(e.target.value)}
          className={FIELD}
        />
      </Field>
      <Problem text={error} />
      <Submit>Create vault</Submit>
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
    <form onSubmit={submit}>
      <Field label="Master password">
        <input
          type="password"
          aria-invalid={Boolean(error)}
          aria-describedby={error ? errorId : undefined}
          autoComplete="current-password"
          value={password}
          onChange={(e) => setPassword(e.target.value)}
          className={FIELD}
          ref={first}
        />
      </Field>
      {error && (
        <p className="text-error" role="alert" id={errorId}>
          {error}
        </p>
      )}
      <div className="flex gap-2">
        <Submit>Unlock</Submit>
        {keychain && (
          <button
            type="button"
            disabled={asking}
            onClick={() => {
              setAsking(true);
              store
                .unlockWithKeychain()
                .then(unlocked)
                .catch((failure: unknown) => setError(messageOf(failure)))
                .finally(() => setAsking(false));
            }}
            className="tm-btn"
          >
            {keychain}
          </button>
        )}
      </div>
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
    <div>
      <h4>Identities</h4>
      <div className="flex flex-wrap gap-2">
        <button type="button" className="tm-btn" onClick={() => setEdit("generate")}>
          Generate key
        </button>
        <button type="button" className="tm-btn" onClick={() => setEdit("import")}>
          Import key
        </button>
      </div>
      {identities.length === 0 ? (
        <p>No identities in Personal vault.</p>
      ) : (
        <ul aria-label="Identities">
          {identities.map((item) => (
            <li key={item.id}>
              <button className="tm-key-row" type="button" onClick={() => setSelected(item.id)}>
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
                    ]
                      .filter(Boolean)
                      .join(" \u00b7 ")}{" "}
                    {"\u00b7"}{" "}
                    {assignments
                      ? assignments.labelsByIdentity.get(item.id)?.join(", ") || "Not used"
                      : "Host assignments unavailable"}
                  </small>
                </span>
                <code>
                  <Fingerprint line={item.publicKey} short />
                </code>
              </button>
            </li>
          ))}
        </ul>
      )}
      {status && <Settings store={store} status={status} />}
    </div>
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
  { value: "ed25519", label: "Generate Ed25519 (recommended)" },
  { value: "ecdsa-p256", label: "Generate ECDSA P-256" },
  { value: "ecdsa-p384", label: "Generate ECDSA P-384" },
  { value: "ecdsa-p521", label: "Generate ECDSA P-521" },
  { value: "rsa3072", label: "Generate RSA 3072" },
  { value: "rsa4096", label: "Generate RSA 4096 (slow)" },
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
        sync: shared && !reads,
      })
      .then(onDone)
      .catch((failure: unknown) => setError(messageOf(failure)))
      .finally(() => setSaving(false));
  };
  const form = (
    <form
      id={formId}
      onChange={() => setModified(true)}
      onSubmit={submit}
      aria-label={identity ? `Edit ${identity.name}` : "New identity"}
      className="mb-3 rounded border border-current/15 p-3"
    >
      <Field label="Name">
        <input
          required
          value={name}
          onChange={(e) => setName(e.target.value)}
          className={FIELD}
          ref={first}
        />
      </Field>
      <Field label="User">
        <input
          value={user}
          onChange={(e) => setUser(e.target.value)}
          spellCheck={false}
          className={FIELD}
        />
      </Field>
      <SlotSource
        label="Password"
        slot="password"
        reference={refs.password}
        like={vaultBeside(refs, "password")}
        onChange={reference("password")}
      >
        <Field label={storedPassword ? "Password (stored; type to replace)" : "Password"}>
          <input
            type="password"
            autoComplete="off"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            disabled={removePassword}
            className={FIELD}
          />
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
        <Field label={storedKey ? "Key (one is stored)" : "Key"}>
          <select
            value={source}
            onChange={(e) => {
              const chosen = KEY_SOURCES.find((k) => k.value === e.target.value);
              if (chosen) setSource(chosen.value);
            }}
            disabled={removeKey}
            className={FIELD}
          >
            {KEY_SOURCES.map(({ value, label }) => (
              <option key={value} value={value}>
                {storedKey && value !== "paste" ? `${label}, replacing the stored one` : label}
              </option>
            ))}
          </select>
        </Field>
        {source === "paste" && (
          <Field
            label={storedKey ? "Private key (stored; paste to replace)" : "Private key (OpenSSH)"}
          >
            <textarea
              value={privateKey}
              onChange={(e) => setPrivateKey(e.target.value)}
              disabled={removeKey}
              rows={3}
              spellCheck={false}
              placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
              className={`${FIELD} font-mono text-xs`}
            />
          </Field>
        )}
        {source === "paste" && !removeKey && privateKey.trim() && (
          <Field label="OpenSSH user certificate (optional)">
            <textarea
              rows={2}
              value={certificate}
              onChange={(e) => setCertificate(e.target.value)}
              className={FIELD}
              spellCheck={false}
            />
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
            <input
              type="password"
              autoComplete="off"
              value={passphrase}
              onChange={(e) => setPassphrase(e.target.value)}
              className={FIELD}
            />
          </Field>
        </SlotSource>
      )}
      <label className="mb-1 flex items-center gap-2">
        <input
          type="checkbox"
          checked={shared && !reads}
          disabled={reads}
          onChange={(e) => setShared(e.target.checked)}
        />
        Share through sync
      </label>
      <p className="mb-3 text-xs opacity-70">
        {reads
          ? identity?.sync
            ? "It reads a password manager, so it stops syncing. The other devices keep the password and key they already have: change them on the target."
            : "It reads a password manager, so it stays on this device. Other devices sign in to the manager themselves."
          : shared
            ? "Its password and key go to every device that syncs, sealed with the sync key. Stopping later does not take them back from the other devices or the target: change the password and key then."
            : "Kept on this device only. Hosts that use it still sync, and log in elsewhere only where this identity is too."}
      </p>
      {addsReferences(sent, was) && (
        <p className="mb-3 text-xs opacity-70">
          Saving asks you, in a system dialog, to allow each new password manager reference.
          Tauminus reads it only when a host asks for that secret, and keeps no copy.
        </p>
      )}
      <Problem text={error} />
      {!compact && (
        <div className="flex gap-2">
          <span className="flex-1" />
          <button type="button" onClick={onDone} className="tm-btn">
            Cancel
          </button>
          <Submit disabled={saving}>{saving && generate ? "Generating…" : "Save"}</Submit>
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
    <details className="rounded border border-current/15 px-3 py-2">
      <summary className="cursor-pointer select-none">Settings</summary>
      <div className="mt-2">
        {status.idleLimitMinutes && (
          <p>System policy limits vault inactivity to {status.idleLimitMinutes} minutes.</p>
        )}
        <Field label="Lock after this long unused">
          <select
            value={status.idleMinutes}
            onChange={(e) => {
              begin();
              store.setIdle(Number(e.target.value)).catch(report);
            }}
            className={FIELD}
          >
            {Array.from(
              new Set([
                ...IDLE_CHOICES,
                status.idleMinutes,
                ...(status.idleLimitMinutes ? [status.idleLimitMinutes] : []),
              ]),
            )
              .filter((minutes) => !status.idleLimitMinutes || minutes <= status.idleLimitMinutes)
              .toSorted((a, b) => a - b)
              .map((minutes) => (
                <option key={minutes} value={minutes}>
                  {minutes % 60 !== 0 ? `${minutes} min` : `${minutes / 60} h`}
                </option>
              ))}
          </select>
        </Field>
        <label className="mb-1 flex items-center gap-2">
          <input
            type="checkbox"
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
        {enabling && (
          <div className="mb-2 flex items-end gap-2">
            <label className="flex-1">
              <span className="mb-1 block text-xs opacity-80">
                Master password, to turn this on
              </span>
              <input
                type="password"
                autoComplete="current-password"
                value={confirmPassword}
                onChange={(e) => setConfirmPassword(e.target.value)}
                className={FIELD}
              />
            </label>
            <button
              type="button"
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
              className="tm-btn"
            >
              Turn on
            </button>
          </div>
        )}
        <p className="mb-3 text-xs opacity-60">
          {keychain.kind === "unavailable"
            ? `Unavailable: ${keychain.reason}`
            : "Anyone who can open your keychain can then open the vault."}
        </p>
        {keychain.kind === "on" && (
          <>
            <label className="mb-1 flex items-center gap-2">
              <input
                type="checkbox"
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
            <p className="mb-3 text-xs opacity-60">
              {status.presence.unavailable === null
                ? `${status.presence.name} confirms it is you before Tauminus uses its keychain key. Other programs running as you can still read that key.`
                : keychain.presence
                  ? `Unavailable: ${status.presence.unavailable}. Turn the keychain off to remove this check; the master password still unlocks.`
                  : `Unavailable: ${status.presence.unavailable}`}
            </p>
          </>
        )}
        <form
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
          <Field label="Current master password">
            <input
              type="password"
              autoComplete="current-password"
              value={current}
              onChange={(e) => setCurrent(e.target.value)}
              className={FIELD}
            />
          </Field>
          <Field label="New master password">
            <input
              type="password"
              autoComplete="new-password"
              value={next}
              onChange={(e) => setNext(e.target.value)}
              className={FIELD}
            />
          </Field>
          {changed && <output className="mb-2 block text-xs">{changed}</output>}
          <Problem text={error} />
          <Submit>Change password</Submit>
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
    <label className="-mt-2 mb-3 flex items-center gap-2 text-xs">
      <input type="checkbox" checked={checked} onChange={(e) => onChange(e.target.checked)} />
      <span>{children}</span>
    </label>
  );
}

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <label className="mb-3 block">
      <span className="mb-1.5 block text-[13px] font-medium text-muted">{label}</span>
      {children}
    </label>
  );
}

function Problem({ text }: { text: string | undefined }) {
  return text ? (
    <p role="alert" className="mb-3 text-error">
      {text}
    </p>
  ) : null;
}

function Submit({ children, disabled }: { children: ReactNode; disabled?: boolean }) {
  return (
    <button type="submit" disabled={disabled} className="tm-btn tm-btn-primary">
      {children}
    </button>
  );
}
