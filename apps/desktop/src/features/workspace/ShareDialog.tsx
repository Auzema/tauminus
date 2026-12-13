// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
/* oxlint-disable jsx-a11y/prefer-tag-over-role, jsx-a11y/no-noninteractive-element-to-interactive-role -- The invite field is an editable combobox with its own listbox, as the palette's; the marks are inline SVG with a name. */

// A local preview of sharing options. Only the relay could publish a link,
// deliver an invitation, or acknowledge a connected viewer.

import { type KeyboardEvent, useId, useRef, useState, useSyncExternalStore } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { Button, IconButton } from "@/design/Button.tsx";
import { cx } from "@/design/cx.ts";
import { Dialog } from "@/design/Dialog.tsx";
import { Close, Share as ShareIcon, Warning } from "@/design/icons.tsx";
import { Select } from "@/design/Select.tsx";
import { isProd } from "@/features/hosts/hosts-store.ts";

import { type PaneId, paneIds } from "./layout.ts";
import {
  LINK_EXPIRY,
  type LinkExpiry,
  type Member,
  type Role,
  SHARE_SCOPE,
  type ShareAction,
  type ShareScope,
  TEAM,
  inviteMatches,
  resolveInvitee,
  scrollbackText,
  sharesOf,
  sharingStatus,
} from "./share.ts";
import type { Tab } from "./workspace.ts";

const EXPIRIES: readonly LinkExpiry[] = ["1h", "24h", "7d"];
const EXPIRY_OPTIONS = EXPIRIES.map((value) => ({ value, label: LINK_EXPIRY[value] }));
/** A picked option back to its type. */
const expiryOf = (value: string): LinkExpiry => EXPIRIES.find((e) => e === value) ?? "1h";
const roleOf = (value: string): Role => (value === "control" ? "control" : "view");
const ROLE_OPTIONS = [
  { value: "view", label: "View only" },
  { value: "control", label: "Can request control" },
];

/** Every share of the window, read for React. */
function useShares(shell: Workbench) {
  const store = sharesOf(shell);
  return useSyncExternalStore(store.subscribe, store.getSnapshot);
}

export function ShareDialog({ shell, tab }: { shell: Workbench; tab: Tab }) {
  const names = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getSnapshot);
  const hosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const paneId = tab.focused;
  const share = useShares(shell).get(paneId);
  const store = sharesOf(shell);
  const [scope, setScope] = useState<ShareScope>("now");
  const [expiry, setExpiry] = useState<LinkExpiry>("1h");
  const [picked, setPicked] = useState<Member[]>([]);
  const [role, setRole] = useState<Role>("view");
  const [note, setNote] = useState("");
  const id = useId();
  const host = tab.host === null ? undefined : hosts.view.hosts.find((h) => h.id === tab.host);
  const close = () => shell.tabs.showShare(undefined);
  const description = `${names.get(tab.id) || "Terminal"}: ${shell.tabs.placeLabel(tab)}`;

  if (!share?.active) {
    const lines = shell.workspace.terminal(paneId)?.terminal.buffer.active.length ?? 0;
    return (
      <Dialog
        size="md"
        className="tm-workspace-dialog tm-share-dialog"
        title="Session sharing preview"
        description={description}
        onClose={close}
        footer={
          <>
            <Button onClick={close}>Cancel</Button>
            <Button
              variant="primary"
              icon={<ShareIcon />}
              onClick={() => store.start(paneId, { scope, linkExpiry: expiry })}
            >
              Start preview
            </Button>
          </>
        }
      >
        <p>
          This preview stays in this window. Live viewing, share links and invitations require a
          connected relay.
        </p>
        {host && isProd(host) && (
          <p className="tm-share-warn">
            Production host {host.label}. Live control would let another person run commands here.
          </p>
        )}
        <fieldset className="tm-share-scope">
          <legend id={`${id}-scope`}>Proposed output scope</legend>
          <div role="radiogroup" aria-labelledby={`${id}-scope`}>
            <label className="tm-choice">
              <input
                type="radio"
                className="tm-radio"
                name={`${id}-scope`}
                checked={scope === "now"}
                onChange={() => setScope("now")}
              />
              <span>
                From now on
                <small>Include output from this point forward.</small>
              </span>
            </label>
            <label className="tm-choice">
              <input
                type="radio"
                className="tm-radio"
                name={`${id}-scope`}
                checked={scope === "start"}
                onChange={() => setScope("start")}
              />
              <span>
                From the start of the session
                <small>{scrollbackText(lines)}</small>
                <small className="tm-share-warn">
                  <Warning aria-hidden /> Earlier output can contain secrets, tokens or prod data.
                </small>
              </span>
            </label>
          </div>
        </fieldset>
        <div className="tm-share-expiry">
          <span id={`${id}-expiry`}>Proposed link expiry</span>
          <Select
            aria-labelledby={`${id}-expiry`}
            value={expiry}
            options={EXPIRY_OPTIONS}
            onChange={(value) => setExpiry(expiryOf(value))}
          />
        </div>
      </Dialog>
    );
  }

  const act = (action: ShareAction) => store.act(paneId, action);
  const selectedNames = share.invitees.map((person) => person.name);
  const allIn = TEAM.every((member) => selectedNames.includes(member.name));
  const invite = (people: Member[]) => {
    for (const member of people) act({ t: "invite", name: member.name, role });
    setNote(`Added ${people.map((member) => member.name).join(", ")} to the preview.`);
    setPicked([]);
  };
  const inviteOff = allIn
    ? "All example contacts are in the preview"
    : picked.length
      ? undefined
      : "Add a name or email first";
  return (
    <Dialog
      size="md"
      className="tm-workspace-dialog tm-share-dialog"
      title="Session sharing preview"
      description={description}
      onClose={close}
      footer={
        <>
          <Button
            variant="danger"
            onClick={() => {
              act({ t: "end" });
              close();
            }}
          >
            End preview
          </Button>
          <Button variant="primary" onClick={close}>
            Done
          </Button>
        </>
      }
    >
      <p>Preview only. No relay is connected. Links and invitations are unavailable.</p>
      <div className="flex items-center gap-2">
        <p data-testid="share-scope" className="mr-auto">
          Output scope: <strong>{SHARE_SCOPE[share.scope]}</strong>
        </p>
        <Select
          aria-label="Proposed link expiry"
          value={share.linkExpiry}
          options={EXPIRY_OPTIONS}
          onChange={(value) => act({ t: "expiry", value: expiryOf(value) })}
        />
      </div>
      <div className="flex items-end gap-2">
        <InviteField
          picked={picked}
          setPicked={setPicked}
          taken={selectedNames}
          disabled={allIn}
          onSubmit={invite}
        />
        <Select
          aria-label="Role"
          value={role}
          options={ROLE_OPTIONS}
          onChange={(value) => setRole(roleOf(value))}
        />
        <Button
          variant="primary"
          {...(inviteOff ? { disabled: true, reason: inviteOff } : {})}
          onClick={() => invite(picked)}
        >
          Add to preview
        </Button>
      </div>
      {note && <output className="block text-muted">{note}</output>}
      <ul aria-label="Preview invitees" className="flex flex-col gap-1">
        {share.invitees.map((person) => (
          <li key={person.name} className="flex items-center gap-2">
            <span className="flex-1">
              {person.name} <small className="text-muted">Example contact</small>
            </span>
            <Select
              aria-label={`Proposed role for ${person.name}`}
              value={person.role}
              options={ROLE_OPTIONS}
              onChange={(value) => act({ t: "role", name: person.name, role: roleOf(value) })}
            />
            <IconButton
              size="sm"
              label={`Remove ${person.name}`}
              icon={<Close />}
              onClick={() => act({ t: "revoke", name: person.name })}
            />
          </li>
        ))}
      </ul>
    </Dialog>
  );
}

/**
 * Names or emails of the team as chips, with suggestions, accents ignored.
 * Enter, comma or Tab adds; Backspace on an empty field removes the last
 * chip. Only the example contacts can be added to a preview.
 */
function InviteField({
  picked,
  setPicked,
  taken,
  disabled,
  onSubmit,
}: {
  picked: Member[];
  setPicked: (members: Member[]) => void;
  taken: readonly string[];
  disabled: boolean;
  onSubmit: (members: Member[]) => void;
}) {
  const [text, setText] = useState("");
  const [error, setError] = useState("");
  const [open, setOpen] = useState(false);
  const [hi, setHi] = useState(0);
  const id = useId();
  const input = useRef<HTMLInputElement>(null);
  const used = [...taken, ...picked.map((m) => m.name)];
  const list = open ? inviteMatches(text, TEAM, used) : [];
  const add = (m: Member) => {
    setPicked([...picked, m]);
    setText("");
    setError("");
    setHi(0);
    input.current?.focus();
  };
  const commit = (): boolean => {
    const resolved = resolveInvitee(text, TEAM, used);
    if (!resolved) return false;
    if ("error" in resolved) setError(resolved.error);
    else add(resolved.member);
    return true;
  };
  const onKey = (e: KeyboardEvent<HTMLInputElement>) => {
    const highlighted = list[hi];
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      setOpen(true);
      if (list.length)
        setHi((h) => (h + (e.key === "ArrowDown" ? 1 : list.length - 1)) % list.length);
    } else if (e.key === "Enter") {
      e.preventDefault();
      if (highlighted && text.trim()) add(highlighted);
      else if (!commit() && picked.length) onSubmit(picked);
    } else if (e.key === "," || e.key === ";" || (e.key === "Tab" && text.trim())) {
      e.preventDefault();
      if (highlighted && text.trim()) add(highlighted);
      else commit();
    } else if (e.key === "Backspace" && !text && picked.length) {
      setPicked(picked.slice(0, -1));
    } else if (e.key === "Escape" && list.length) {
      e.stopPropagation();
      setOpen(false);
    }
  };
  return (
    <div className="relative flex min-w-0 flex-1 flex-col gap-1">
      <label htmlFor={`${id}-in`}>Example contacts</label>
      <div
        className={cx(
          "tm-input flex min-h-8 flex-wrap items-center gap-1",
          error && "border-danger-line",
        )}
      >
        {picked.map((m) => (
          <span
            key={m.name}
            data-chip
            title={m.email}
            className="flex items-center gap-0.5 rounded-full bg-surface-3 pl-2"
          >
            {m.name}
            <IconButton
              size="sm"
              label={`Remove ${m.name}`}
              icon={<Close />}
              onClick={() => setPicked(picked.filter((x) => x.name !== m.name))}
            />
          </span>
        ))}
        <input
          ref={input}
          id={`${id}-in`}
          role="combobox"
          aria-expanded={list.length > 0}
          aria-controls={`${id}-list`}
          aria-autocomplete="list"
          aria-activedescendant={list.length ? `${id}-o${String(hi)}` : undefined}
          aria-invalid={!!error}
          aria-describedby={error ? `${id}-err` : undefined}
          disabled={disabled}
          autoComplete="off"
          spellCheck={false}
          className="min-w-24 flex-1 bg-transparent outline-none"
          placeholder={
            disabled
              ? "All example contacts are in the preview"
              : picked.length
                ? ""
                : "Name or email"
          }
          value={text}
          onChange={(e) => {
            setText(e.target.value);
            setError("");
            setOpen(true);
            setHi(0);
          }}
          onFocus={() => setOpen(true)}
          onBlur={() => setOpen(false)}
          onKeyDown={onKey}
        />
      </div>
      {list.length > 0 && (
        <ul
          id={`${id}-list`}
          role="listbox"
          aria-label="Example contacts"
          className="absolute top-full z-30 mt-1 w-full rounded-[var(--tm-radius)] border border-line bg-surface-3 p-1 shadow-[var(--tm-elev-2)]"
        >
          {list.map((m, i) => (
            <li
              key={m.name}
              id={`${id}-o${String(i)}`}
              role="option"
              aria-selected={i === hi}
              className={cx("flex gap-2 rounded px-2 py-1", i === hi && "bg-hover")}
              onMouseEnter={() => setHi(i)}
              onMouseDown={(e) => {
                e.preventDefault();
                add(m);
              }}
            >
              <span>{m.name}</span>
              <small className="text-muted">{m.email}</small>
            </li>
          ))}
        </ul>
      )}
      {error && (
        <span id={`${id}-err`} role="alert" className="text-error">
          {error}
        </span>
      )}
    </div>
  );
}

export function ShareBar({
  shell,
  tabId,
  paneId,
}: {
  shell: Workbench;
  tabId: string;
  paneId: PaneId;
}) {
  const share = useShares(shell).get(paneId);
  if (!share?.active) return null;
  const store = sharesOf(shell);
  const act = (action: ShareAction) => store.act(paneId, action);
  return (
    <section
      aria-label="Session sharing preview"
      data-share-bar
      className="flex h-[26px] shrink-0 items-center gap-2 border-b border-[var(--tm-share-line)] bg-[var(--tm-share-soft)] px-2 text-[length:var(--tm-fs-xs)] [&_button]:rounded-[var(--tm-radius-sm)] [&_button]:px-1.5 [&_button:hover]:bg-hover"
    >
      <span className="flex items-center gap-1.5 font-semibold text-[var(--tm-share)]">
        Sharing preview
      </span>
      <span className="min-w-0 truncate text-muted">{SHARE_SCOPE[share.scope]}</span>
      <span className="flex-1" />
      <button
        type="button"
        onClick={() => {
          shell.workspace.activateTab(tabId);
          shell.workspace.focusPane(paneId);
          shell.tabs.showShare(tabId);
        }}
      >
        Manage…
      </button>
      <button type="button" onClick={() => act({ t: "end" })}>
        End preview
      </button>
    </section>
  );
}

/** A preview marker has no live viewer count. */
export function ShareMark({ shell, tab }: { shell: Workbench; tab: Tab }) {
  const all = useShares(shell);
  if (!paneIds(tab.root).some((id) => all.get(id)?.active)) return null;
  return (
    <span
      role="img"
      aria-label="Local sharing preview"
      data-tip="Local sharing preview"
      data-testid="share-mark"
      className="flex shrink-0 items-center gap-0.5 text-[var(--tm-share)]"
    >
      <ShareIcon aria-hidden className="size-3" />
    </span>
  );
}

/** The status bar reopens a preview on its original pane. */
export function ShareStatus({ shell }: { shell: Workbench }) {
  const all = useShares(shell);
  const snapshot = useSyncExternalStore(shell.workspace.subscribe, shell.workspace.getSnapshot);
  const tabOf = (paneId: PaneId) => snapshot.tabs.find((t) => paneIds(t.root).includes(paneId));
  const previews = [...all].filter(([id, s]) => s.active && tabOf(id));
  const first = previews[0]?.[0];
  if (first === undefined) return null;
  return (
    <button
      type="button"
      aria-haspopup="dialog"
      data-tip="Manage sharing preview"
      data-share-status
      className="flex items-center gap-1 hover:text-foreground"
      onClick={() => {
        const tab = tabOf(first);
        if (!tab) return;
        shell.workspace.activateTab(tab.id);
        shell.workspace.focusPane(first);
        shell.tabs.showShare(tab.id);
      }}
    >
      <ShareIcon aria-hidden className="size-3" />
      {sharingStatus(previews.length)}
    </button>
  );
}
