// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Proposed sharing settings and example contacts belong to this window.
// Only a terminal-sharing relay can publish a link or confirm a participant.

import type { Workbench } from "@/app/workbench.ts";

import type { PaneId } from "./layout.ts";

export type Role = "view" | "control";
interface PreviewInvitee {
  readonly name: string;
  readonly role: Role;
}
export type LinkExpiry = "1h" | "24h" | "7d";
export const LINK_EXPIRY: Record<LinkExpiry, string> = {
  "1h": "1 hour",
  "24h": "24 hours",
  "7d": "7 days",
};
/** Output range selected in the local preview. */
export type ShareScope = "now" | "start";
export const SHARE_SCOPE: Record<ShareScope, string> = {
  now: "From now on",
  start: "Whole session",
};

interface Share {
  readonly active: boolean;
  readonly linkExpiry: LinkExpiry;
  readonly scope: ShareScope;
  readonly invitees: readonly PreviewInvitee[];
}

export interface Member {
  readonly name: string;
  readonly email: string;
}

/** Example contacts for choosing roles in the preview. */
export const TEAM: readonly Member[] = [
  { name: "Linh", email: "linh@example.com" },
  { name: "Minh", email: "minh.tran@example.com" },
  { name: "Quang", email: "quang@example.com" },
  { name: "Thảo", email: "thao.nguyen@example.com" },
];

export const sharingStatus = (count: number) =>
  `${String(count)} sharing preview${count === 1 ? "" : "s"}`;

export const scrollbackText = (lines: number) =>
  `Includes ${String(lines)} line${lines === 1 ? "" : "s"} of scrollback in the proposed scope.`;

/** Lower case without accents: "Thảo" matches "thao". */
const fold = (x: string) =>
  x.normalize("NFD").replace(/\p{M}/gu, "").replace(/đ/gu, "d").toLowerCase().trim();
const EMAIL = /^[^\s@]+@[^\s@]+\.[^\s@]+$/u;

/** Members whose name or email holds the query, accents ignored, minus `taken`. At most 6. */
export function inviteMatches(
  query: string,
  team: readonly Member[],
  taken: readonly string[],
): Member[] {
  const k = fold(query);
  return team
    .filter(
      (m) =>
        !taken.includes(m.name) && (!k || fold(m.name).includes(k) || fold(m.email).includes(k)),
    )
    .slice(0, 6);
}

/** Resolve typed input to an example contact. Blank input makes no selection. */
export function resolveInvitee(
  text: string,
  team: readonly Member[],
  taken: readonly string[],
): { member: Member } | { error: string } | null {
  const k = fold(text);
  if (!k) return null;
  const exact = team.find((m) => fold(m.name) === k || fold(m.email) === k);
  if (exact) {
    return taken.includes(exact.name)
      ? { error: `${exact.name} is already in the preview` }
      : { member: exact };
  }
  if (EMAIL.test(text.trim())) return { error: "Choose an example team member for this preview." };
  const some = inviteMatches(text, team, taken);
  if (some.length === 1 && some[0]) return { member: some[0] };
  return {
    error: some.length
      ? `More than one member matches “${text.trim()}”. Pick one from the list.`
      : `No team member matches “${text.trim()}”`,
  };
}

export type ShareAction =
  | { t: "invite"; name: string; role: Role }
  | { t: "role"; name: string; role: Role }
  | { t: "revoke"; name: string }
  | { t: "end" }
  | { t: "expiry"; value: LinkExpiry };

/** A share after one action. Pure. */
function shareAct(s: Share, a: ShareAction): Share {
  if (!s.active) return s;
  switch (a.t) {
    case "invite":
      return s.invitees.some((person) => person.name === a.name)
        ? s
        : { ...s, invitees: [...s.invitees, { name: a.name, role: a.role }] };
    case "role":
      return {
        ...s,
        invitees: s.invitees.map((person) =>
          person.name === a.name ? { ...person, role: a.role } : person,
        ),
      };
    case "revoke":
      return { ...s, invitees: s.invitees.filter((person) => person.name !== a.name) };
    case "expiry":
      return { ...s, linkExpiry: a.value };
    case "end":
      return { ...s, active: false, invitees: [] };
    default:
      return s;
  }
}

/** The shares of one window, by pane. Subscribable for React. */
export class ShareStore {
  #shares = new Map<PaneId, Share>();
  #snapshot: ReadonlyMap<PaneId, Share> = new Map();
  #listeners = new Set<() => void>();

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  getSnapshot = (): ReadonlyMap<PaneId, Share> => this.#snapshot;

  get(paneId: PaneId): Share | undefined {
    return this.#shares.get(paneId);
  }

  /** Starts a local preview. Only a relay could issue a link or report a connected viewer. */
  start(paneId: PaneId, opts: { scope: ShareScope; linkExpiry: LinkExpiry }): void {
    if (this.#shares.get(paneId)?.active) return;
    this.#set(paneId, { active: true, ...opts, invitees: [] });
  }

  act(paneId: PaneId, action: ShareAction): void {
    const current = this.#shares.get(paneId);
    if (current) this.#set(paneId, shareAct(current, action));
  }

  /** Panes with an open preview, in the order they started. */
  active(): PaneId[] {
    return [...this.#shares].filter(([, s]) => s.active).map(([id]) => id);
  }

  #set(paneId: PaneId, share: Share): void {
    this.#shares.set(paneId, share);
    this.#snapshot = new Map(this.#shares);
    for (const listener of this.#listeners) listener();
  }
}

const stores = new WeakMap<Workbench, ShareStore>();
/** The window's shares. */
export function sharesOf(shell: Workbench): ShareStore {
  let store = stores.get(shell);
  if (!store) {
    store = new ShareStore();
    stores.set(shell, store);
  }
  return store;
}
