// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Agents list as the sidebar sees it, outside React: the rows the backend
// streams, the fixed groups they fall in, and how many wait for input. The
// backend owns the data; this store only keeps the last stream and hands out
// an immutable snapshot for `useSyncExternalStore`.
//
// A row reported again without a change of group or unseen keeps its place, so
// the list never reorders under the eye. Cost: O(n) per event for n rows, and
// O(n log n) on the events that regroup.

import {
  type AgentKeyView,
  type AgentListEventView,
  type AgentRowView,
  type AgentsClient,
  agentKeyId,
  applyAgentEvent,
} from "@/ipc/agents.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";

import {
  type AgentGroupRows,
  AgentOrder,
  groupOf,
  groupRows,
  needsInputCount,
} from "./agents-list.ts";

/** The Agents share on a device that saved none. */
export const AGENTS_DEFAULT = 35;

/** One reading of the Agents list: the rows, their groups, and the input badge. */
export interface AgentsSnapshot {
  readonly rows: AgentRowView[];
  readonly groups: AgentGroupRows[];
  readonly needsInput: number;
  /** The stream has delivered at least one event; before that the list is still opening. */
  readonly loaded: boolean;
  /** Why the stream could not be opened, or `undefined` while it is healthy. */
  readonly error: string | undefined;
  /** When the last event was applied (`Date.now()`), so relative times can advance. */
  readonly at: number;
}

/** The region's own chrome: the divider share and whether the region is collapsed. Memory only. */
export interface AgentsChrome {
  readonly share: number;
  readonly collapsed: boolean;
}

const EMPTY: AgentsSnapshot = {
  rows: [],
  groups: [],
  needsInput: 0,
  loaded: false,
  error: undefined,
  at: 0,
};

/**
 * Whether `rows` changed in a way that moves a row: a row added or gone, or
 * one whose group or unseen mark changed. A change of `changedMs` or `stale`
 * alone keeps every place. O(n).
 */
function needsRegroup(before: readonly AgentRowView[], rows: readonly AgentRowView[]): boolean {
  if (before.length !== rows.length) return true;
  const old = new Map(before.map((row) => [agentKeyId(row.key), row]));
  for (const row of rows) {
    const was = old.get(agentKeyId(row.key));
    if (!was || was.unseen !== row.unseen || groupOf(was) !== groupOf(row)) return true;
  }
  return false;
}

/**
 * The old groups with each row object swapped for the new one at the same
 * position. The order is untouched, so a row that only reported again keeps
 * its place. O(n).
 */
function reuseGroups(
  groups: readonly AgentGroupRows[],
  rows: readonly AgentRowView[],
): AgentGroupRows[] {
  const fresh = new Map(rows.map((row) => [agentKeyId(row.key), row]));
  return groups.map((group) => ({
    ...group,
    rows: group.rows.map((row) => fresh.get(agentKeyId(row.key)) ?? row),
  }));
}

/**
 * The Agents list of every host. `start` opens the one stream and `dispose`
 * closes it; between them every event makes a new snapshot. The order of a row
 * that only reported again never moves.
 */
export class AgentsStore {
  readonly #client: AgentsClient;
  readonly #listeners = new Set<() => void>();
  readonly #chromeListeners = new Set<() => void>();
  readonly #order = new AgentOrder();
  #rows = new Map<string, AgentRowView>();
  /** The rows with the backend's own unseen mark, ignoring the memory-only override. O(1) to read. */
  #rawRows: AgentRowView[] = [];
  #snapshot: AgentsSnapshot = EMPTY;
  #chrome: AgentsChrome = { share: AGENTS_DEFAULT, collapsed: false };
  #stop: (() => void) | undefined;
  #disposed = false;
  /**
   * Rows the user marked unread on this device. The backend has no unread
   * call (a seen mark never decreases), so this is a memory-only override:
   * such a row counts as unseen for its mark and its sort until it is
   * opened, marked read, removed, or its activity or result changes. A row
   * whose activity or result changed since it was marked drops the override,
   * so a new result is judged on its own. Keyed by {@link agentKeyId}.
   */
  readonly #unread = new Map<
    string,
    { activity: AgentRowView["activity"]; result: AgentRowView["result"] }
  >();

  constructor(client: AgentsClient) {
    this.#client = client;
  }

  /** The client the store streams from, for the seen watcher and the row menu. */
  get client(): AgentsClient {
    return this.#client;
  }

  readonly subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  };

  readonly getSnapshot = (): AgentsSnapshot => this.#snapshot;

  /**
   * The rows with the backend's own unseen mark, before the memory-only unread
   * override. The seen watcher uses this so a row the user marked unread on
   * this device does not call `seen` again after every event. O(1).
   */
  readonly backendRows = (): readonly AgentRowView[] => this.#rawRows;

  /** The chrome listeners: the divider share and the collapsed flag. */
  readonly subscribeChrome = (listener: () => void): (() => void) => {
    this.#chromeListeners.add(listener);
    return () => {
      this.#chromeListeners.delete(listener);
    };
  };

  readonly getChrome = (): AgentsChrome => this.#chrome;

  /** Sets the divider share (percent) and notifies the chrome listeners. */
  setShare(share: number): void {
    if (share === this.#chrome.share) return;
    this.#chrome = { ...this.#chrome, share };
    for (const listener of this.#chromeListeners) listener();
  }

  /** Sets whether the region is collapsed and notifies the chrome listeners. */
  setCollapsed(collapsed: boolean): void {
    if (collapsed === this.#chrome.collapsed) return;
    this.#chrome = { ...this.#chrome, collapsed };
    for (const listener of this.#chromeListeners) listener();
  }

  /**
   * Opens the stream once; the rows arrive as events and make new snapshots.
   * A `list` that only settles after a `dispose` is stopped at once, and a
   * rejected `list` puts its message in the snapshot instead of surfacing as
   * an unhandled rejection.
   */
  start(): void {
    void this.#client
      .list((event) => this.#apply(event))
      .then(
        (stop) => {
          if (this.#disposed) {
            stop();
            return;
          }
          this.#stop = stop;
        },
        (error: unknown) => {
          if (this.#disposed) return;
          this.#set({ ...this.#snapshot, loaded: true, error: messageOf(error) });
        },
      );
  }

  /** Closes the stream; events after this are ignored. */
  dispose(): void {
    this.#disposed = true;
    this.#stop?.();
    this.#stop = undefined;
  }

  #apply(event: AgentListEventView): void {
    if (this.#disposed) return;
    const before = this.#snapshot.rows;
    this.#rows = applyAgentEvent(this.#rows, event);
    // A row whose activity or result changed since it was marked unread drops
    // the override; a row that only reported again keeps it.
    for (const [id, mark] of this.#unread) {
      const row = this.#rows.get(id);
      if (!row || row.activity !== mark.activity || row.result !== mark.result) {
        this.#unread.delete(id);
      }
    }
    this.#order.observe(event);
    this.#rawRows = [...this.#rows.values()];
    const rows = this.#withUnread(this.#rawRows);
    const groups = needsRegroup(before, rows)
      ? groupRows(rows, this.#order)
      : reuseGroups(this.#snapshot.groups, rows);
    this.#set({
      rows,
      groups,
      needsInput: needsInputCount(rows),
      loaded: true,
      error: undefined,
      at: Date.now(),
    });
  }

  /**
   * The rows with the memory-only unread override applied: a row the user
   * marked unread shows as unseen. O(n).
   */
  #withUnread(rows: AgentRowView[]): AgentRowView[] {
    if (this.#unread.size === 0) return rows;
    return rows.map((row) =>
      this.#unread.has(agentKeyId(row.key)) && !row.unseen ? { ...row, unseen: true } : row,
    );
  }

  /**
   * Marks `key` read on this device: the backend is told, and any memory-only
   * unread override for it is dropped. A row that is not in the list is
   * ignored. Rejections go to `onError`, so the row simply stays as it was.
   */
  markRead(key: AgentKeyView, onError: (message: string) => void): void {
    const id = agentKeyId(key);
    this.#unread.delete(id);
    void this.#client.seen(key).catch((error: unknown) => onError(messageOf(error)));
    this.#rebuild();
  }

  /**
   * Marks `key` unread on this device, a memory-only override (the backend has
   * no unread call): the row counts as unseen for its mark and its sort until
   * it is opened, marked read, removed, or its activity or result changes. A
   * row that is not finished (no Completed or Failed result) is ignored.
   */
  markUnread(key: AgentKeyView): void {
    const row = this.#rows.get(agentKeyId(key));
    if (!row || (row.result !== "completed" && row.result !== "failed")) return;
    this.#unread.set(agentKeyId(key), { activity: row.activity, result: row.result });
    this.#rebuild();
  }

  /**
   * Drops the memory-only unread override for `key`, if any: the row counts as
   * seen again for its mark and its sort. Used when the session's tab becomes
   * the shown one, so opening a row clears the override without waiting for a
   * backend `seen`. O(1) plus a regroup.
   */
  clearUnread(key: AgentKeyView): void {
    if (!this.#unread.delete(agentKeyId(key))) return;
    this.#rebuild();
  }

  /** Regroups the current rows after an unread override changed. O(n log n). */
  #rebuild(): void {
    if (this.#disposed) return;
    const rows = this.#withUnread(this.#rawRows);
    this.#set({
      ...this.#snapshot,
      rows,
      groups: groupRows(rows, this.#order),
      needsInput: needsInputCount(rows),
    });
  }

  #set(next: AgentsSnapshot): void {
    this.#snapshot = next;
    for (const listener of this.#listeners) listener();
  }
}
