// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The discovered sessions of each saved host as tree rows (spec 6.3, 6.4,
// ADR 0044). The backend places every session: a project that takes it, or
// the reason it waits. This module only sorts what the last scan left into
// the rows the tree draws:
//
//   - a session a project takes is a proposed row under that project;
//   - every other session is a row in the host's Unassigned group, with its
//     reason. The group lists sessions that wait. It is not a project.
//
// What is shown is bounded, and nothing is out of reach. The proposed rows of
// a host and the rows of its Unassigned group are paged apart, PAGE_SIZE
// (256) rows to a page, so a host that lists thousands of sessions costs the
// tree a bounded number of rows, and a session that waits shows in its group
// whatever the proposed rows come to. A list with a remainder ends in a
// "Show N more" row, which asks for its next page: the page a host and a list
// have reached is state of the view (`Pages`), never stored. The group's
// count is the true number of sessions that wait, shown or not. Names and
// reasons come from the host or carry its path text, so control and bidi
// characters are shown as `<U+XXXX>` and long text is cut (`visibleText`).
//
// A session that is open as a tab is the tab's, not a row's: it is left out
// here, and the tab stays where it is. Nothing here is stored.
//
// Cost: O(S + P) per host for S sessions and P projects of the host.

import { visibleText } from "@/features/terminal/visible-text.ts";
import type { ProjectView, SessionInventoryView } from "@/ipc/index.ts";

import { type InventorySnapshot, sessionKey } from "./inventory-store.ts";

/** Rows in a page of one list of one host: its proposed rows, or its Unassigned group. */
export const PAGE_SIZE = 256;
/** Most characters of a session name that are shown. */
const MAX_NAME = 64;
/** Most characters of a reason that are shown. */
const MAX_REASON = 160;

/** One discovered session as a row. `reason` is set when it is unassigned. */
export interface SessionRef {
  /** The session's identity on its host: host, server instance and id. Never its name. */
  readonly key: string;
  readonly host: string;
  readonly runtime: "tmux" | "herdr";
  readonly instance: string;
  readonly id: string;
  /** The creation second the runtime reported; `null` when it did not say. */
  readonly witness: number | null;
  readonly name: string;
  readonly windows: number;
  readonly reason?: string | undefined;
}

/** The two lists of a host that are paged. */
export type SessionList = "proposed" | "unassigned";

/** How many pages of each list a host shows; a host with no entry shows the first. */
export interface Pages {
  readonly proposed: number;
  readonly unassigned: number;
}

/** The first page of each list. */
export const FIRST_PAGE: Pages = { proposed: 1, unassigned: 1 };

/** The pages each host shows, by host id. */
export type PageState = ReadonlyMap<string, Pages>;

/** What one host's session rows are. */
export interface HostSessions {
  /** The proposed sessions shown, by the id of the project that takes them. */
  readonly proposed: ReadonlyMap<string, readonly SessionRef[]>;
  /** The sessions no project takes that are shown, in scan order. */
  readonly unassigned: readonly SessionRef[];
  /** Proposed sessions the pages shown leave out. */
  readonly moreProposed: number;
  /** Sessions that wait that the pages shown leave out. */
  readonly moreUnassigned: number;
  /** Every session that waits, shown or not: the group's count. */
  readonly waiting: number;
}

/** The session rows of each host by its id. A host with none is not in it. */
export type SessionIndex = ReadonlyMap<string, HostSessions>;

const text = (value: string, max: number) => visibleText(value, max).replace(/[\n\t]/g, " ");

function refOf(
  host: string,
  session: SessionInventoryView["sessions"][number],
  reason?: string,
): SessionRef {
  return {
    key: sessionKey(host, session.instance, session.id),
    host,
    runtime: session.runtime === "herdr" ? "herdr" : "tmux",
    instance: session.instance,
    id: session.id,
    witness: session.witness,
    name: text(session.name, MAX_NAME),
    windows: session.windows.length,
    ...(reason === undefined ? {} : { reason: text(reason, MAX_REASON) }),
  };
}

const NO_PAGES: PageState = new Map();

/** The words for a session whose project is no longer one the host lists. */
export const PROJECT_GONE = "The project that took this session is not in the list";

/**
 * Sorts one host's sessions into proposed rows and the Unassigned group, each
 * list cut at its pages (`size` rows to a page, in scan order) with the rest
 * counted. `open` holds the keys of the sessions that are open as tabs: they
 * are left out, and take no room in a page. A session a project takes that the
 * host's project list does not hold (removed since the scan) waits in
 * Unassigned with that reason. O(S), and only the rows shown are built.
 */
export function hostSessions(
  host: string,
  view: SessionInventoryView,
  projects: ReadonlySet<string>,
  open: ReadonlySet<string>,
  pages: Pages = FIRST_PAGE,
  size = PAGE_SIZE,
): HostSessions | undefined {
  const proposed = new Map<string, SessionRef[]>();
  const unassigned: SessionRef[] = [];
  const room = { proposed: size * pages.proposed, unassigned: size * pages.unassigned };
  let proposedSeen = 0;
  let waiting = 0;
  for (const session of view.sessions) {
    if (open.has(sessionKey(host, session.instance, session.id))) continue;
    const { placement } = session;
    if (placement.kind === "project" && projects.has(placement.projectId)) {
      proposedSeen += 1;
      if (proposedSeen > room.proposed) continue;
      const list = proposed.get(placement.projectId);
      const ref = refOf(host, session);
      if (list) list.push(ref);
      else proposed.set(placement.projectId, [ref]);
    } else {
      waiting += 1;
      if (waiting > room.unassigned) continue;
      unassigned.push(
        refOf(host, session, placement.kind === "project" ? PROJECT_GONE : placement.reason),
      );
    }
  }
  if (proposedSeen === 0 && waiting === 0) return undefined;
  return {
    proposed,
    unassigned,
    moreProposed: Math.max(0, proposedSeen - room.proposed),
    moreUnassigned: Math.max(0, waiting - room.unassigned),
    waiting,
  };
}

/**
 * The session rows of every host the inventory knows. `projects` are the
 * projects the tree lists; `ready` says the list was read (before that no
 * session can be placed, so none is shown). `open` is the set of session keys
 * that are open as tabs, and `pages` the pages of each list each host shows.
 * O(S + P).
 */
export function indexSessions(
  inventory: InventorySnapshot,
  projects: readonly ProjectView[],
  open: ReadonlySet<string>,
  ready: boolean,
  pages: PageState = NO_PAGES,
  size = PAGE_SIZE,
): SessionIndex {
  const index = new Map<string, HostSessions>();
  if (!ready) return index;
  const byHost = new Map<string, Set<string>>();
  for (const project of projects) {
    if (project.host === null) continue;
    const ids = byHost.get(project.host);
    if (ids) ids.add(project.id);
    else byHost.set(project.host, new Set([project.id]));
  }
  for (const [host, state] of inventory) {
    if (!state.view) continue;
    const rows = hostSessions(
      host,
      state.view,
      byHost.get(host) ?? new Set(),
      open,
      pages.get(host) ?? FIRST_PAGE,
      size,
    );
    if (rows) index.set(host, rows);
  }
  return index;
}
