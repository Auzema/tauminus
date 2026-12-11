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
  type AgentAttentionView,
  type AgentKeyView,
  type AgentListEventView,
  type AgentRowView,
  type AgentsClient,
  agentKeyId,
  applyAgentEvent,
} from "@/ipc/agents.ts";
import { heldAgentId } from "./held-calls.ts";
import type { ApprovalView } from "@/ipc/guard.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";

import {
  type AgentGroupRows,
  type ListedAgent,
  groupOf,
  inputCountLabel,
  groupRows,
  needsInputCount,
} from "./agents-list.ts";

/** The Agents share on a device that saved none. */
export const AGENTS_DEFAULT = 35;

/** One reading of the Agents list: the rows, their groups, and the input badge. */
export interface AgentsSnapshot {
  readonly rows: ListedAgent[];
  readonly groups: AgentGroupRows[];
  readonly needsInput: number;
  /** The stream has delivered at least one event; before that the list is still opening. */
  readonly loaded: boolean;
  /** Why the stream could not be opened, or `undefined` while it is healthy. */
  readonly error: string | undefined;
  /** When the last event was applied (`Date.now()`), so relative times can advance. */
  readonly at: number;
}

/** An empty count is confirmed only after the initial subscription has supplied rows. */
export function reportedInputLabel(snapshot: AgentsSnapshot | undefined): string {
  if (!snapshot || snapshot.error !== undefined) return "Input status unavailable";
  return snapshot.loaded ? inputCountLabel(snapshot.needsInput) : "Checking for input…";
}

/** The region's own chrome: the divider share and whether the region is collapsed. Memory only. */
interface AgentsChrome {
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
function needsRegroup(before: readonly ListedAgent[], rows: readonly ListedAgent[]): boolean {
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
  rows: readonly ListedAgent[],
): AgentGroupRows[] {
  const fresh = new Map(rows.map((row) => [agentKeyId(row.key), row]));
  return groups.map((group) => ({
    ...group,
    rows: group.rows.map((row) => fresh.get(agentKeyId(row.key)) ?? row),
  }));
}

type UnreadMark = Pick<AgentRowView, "activity" | "result" | "resultSerial">;

/**
 * The Agents list of every host. `start` opens the one stream and `dispose`
 * closes it; between them every event makes a new snapshot. The order of a row
 * that only reported again never moves.
 */
export class AgentsStore {
  readonly #client: AgentsClient;
  readonly #listeners = new Set<() => void>();
  readonly #attention = new Set<(row: AgentRowView, edge: AgentAttentionView) => void>();
  readonly #chromeListeners = new Set<() => void>();
  #rows = new Map<string, AgentRowView>();
  #held = new Set<string>();

  setHeldCalls(calls: readonly ApprovalView[]): void {
    this.#held = new Set(calls.map((call) => heldAgentId(call.hostId, call.agent)));
    this.#rebuild();
  }
  /** The rows with the backend's own unseen mark, ignoring the memory-only override. O(1) to read. */
  #rawRows: AgentRowView[] = [];
  #snapshot: AgentsSnapshot = EMPTY;
  #chrome: AgentsChrome = { share: AGENTS_DEFAULT, collapsed: false };
  #stop: (() => void) | undefined;
  #disposed = false;
  readonly #cancels = new Map<
    string,
    { row: AgentRowView; timer: ReturnType<typeof setTimeout> }
  >();
  #device: "desktop" | "phone";
  get device() {
    return this.#device;
  }

  /**
   * Rows the user marked unread on this device. The backend has no unread
   * call (a seen mark never decreases), so this is a memory-only override:
   * such a row counts as unseen for its mark and its sort until it is
   * opened, marked read, removed, or its activity or result changes. A row
   * whose activity or result changed since it was marked drops the override,
   * so a new result is judged on its own. Keyed by {@link agentKeyId}.
   */
  readonly #unreadByDevice = {
    desktop: new Map<string, UnreadMark>(),
    phone: new Map<string, UnreadMark>(),
  };
  get #unread() {
    return this.#unreadByDevice[this.device];
  }

  setDevice(device: "desktop" | "phone"): void {
    if (device === this.device) return;
    this.#device = device;
    this.#projectRows();
    this.#rebuild();
  }

  #projectRows(): void {
    this.#rawRows = Array.from(this.#rows.values(), (row) =>
      this.device === "desktop" ? row : { ...row, unseen: row.phoneUnseen === true },
    );
  }

  markShown(key: AgentKeyView, serial: string): Promise<void> {
    return this.#client.seen(key, this.device, serial);
  }

  constructor(client: AgentsClient, device: "desktop" | "phone" = "desktop") {
    this.#device = device;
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

  onAttention(listener: (row: AgentRowView, edge: AgentAttentionView) => void): () => void {
    this.#attention.add(listener);
    return () => this.#attention.delete(listener);
  }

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

  /**
   * Opens the stream again after a failed `start`, from the Retry beside
   * the error. Does nothing while a stream is open or after `dispose`.
   */
  retry(): void {
    if (this.#disposed || this.#stop || this.#snapshot.error === undefined) return;
    this.#set({ ...this.#snapshot, loaded: false, error: undefined });
    this.start();
  }

  /** Closes the stream; events after this are ignored. */
  dispose(): void {
    this.#disposed = true;
    for (const { timer } of this.#cancels.values()) clearTimeout(timer);
    this.#cancels.clear();
    this.#stop?.();
    this.#stop = undefined;
  }

  #apply(event: AgentListEventView): void {
    if (this.#disposed) return;
    const before = this.#snapshot.rows;
    this.#rows = applyAgentEvent(this.#rows, event);
    if (event.kind === "row" && event.attention) {
      const { attention, row } = event;
      const result = attention === "completed" || attention === "failed";
      const unseen = this.#device === "phone" ? row.phoneUnseen : row.unseen;
      if (!result || unseen) {
        for (const listener of this.#attention) listener(row, attention);
      }
    }
    for (const [id, { row: previous }] of this.#cancels) {
      const next = this.#rows.get(id);
      if (
        !next ||
        next.cancelReport !== previous.cancelReport ||
        (!next.guardHeld &&
          !previous.guardHeld &&
          (next.activity !== previous.activity ||
            next.result !== previous.result ||
            next.inputKind !== previous.inputKind ||
            next.source !== previous.source ||
            next.changedMs !== previous.changedMs ||
            (previous.stale && !next.stale)))
      ) {
        this.#endCancel(id);
      }
    }
    // A row whose activity or result changed since it was marked unread drops
    // the override; a row that only reported again keeps it.
    for (const unread of Object.values(this.#unreadByDevice)) {
      for (const [id, mark] of unread) {
        const row = this.#rows.get(id);
        if (
          !row ||
          row.resultSerial !== mark.resultSerial ||
          row.activity !== mark.activity ||
          row.result !== mark.result
        )
          unread.delete(id);
      }
    }
    this.#projectRows();
    const rows = this.#viewRows(this.#rawRows);
    const groups = needsRegroup(before, rows)
      ? groupRows(rows)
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
   * Apply device-local presentation to the backend's rows. O(n).
   */
  #viewRows(rows: AgentRowView[]): ListedAgent[] {
    if (!this.#held.size && this.#unread.size === 0 && this.#cancels.size === 0) return rows;
    return rows.map((row) => {
      const id = agentKeyId(row.key);
      const unseen = row.unseen || this.#unread.has(id);
      const cancel = this.#cancels.get(id);
      if (cancel) {
        // A broker overlay does not confirm cancellation or replace the pending CLI question.
        const prompt = row.guardHeld ? cancel.row : row;
        return {
          ...row,
          activity: prompt.activity,
          inputKind: prompt.inputKind,
          question: prompt.question,
          askedMs: prompt.askedMs,
          changedMs: prompt.changedMs,
          unseen,
          cancelling: true,
        };
      }
      if (this.#held.has(heldAgentId(row.key.hostId, row.agent)))
        return {
          ...row,
          activity: "needsInput",
          inputKind: "permission",
          question: null,
          askedMs: null,
          changedMs: row.guardHeld ? row.changedMs : null,
          stale: false,
          unseen,
        };
      return unseen === row.unseen ? row : { ...row, unseen };
    });
  }

  readonly #muted = new Set<string>();

  noticesMuted(key: AgentKeyView): boolean {
    return this.#muted.has(agentKeyId(key));
  }

  async muteNotices(key: AgentKeyView, muted: boolean | null): Promise<boolean> {
    const actual =
      (await this.#client.muteNotices?.(key, muted)) ?? muted ?? this.noticesMuted(key);
    const id = agentKeyId(key);
    if (actual) this.#muted.add(id);
    else this.#muted.delete(id);
    return actual;
  }

  isCancelling(id: string): boolean {
    return this.#cancels.has(id);
  }

  #endCancel(id: string): void {
    clearTimeout(this.#cancels.get(id)?.timer);
    this.#cancels.delete(id);
  }

  async cancel(key: AgentKeyView, onError: (reason: string) => void): Promise<void> {
    const id = agentKeyId(key);
    const row = this.#rows.get(id);
    if (this.#disposed || !row || this.isCancelling(id)) return;
    const timer = setTimeout(() => {
      this.#endCancel(id);
      this.#rebuild();
      onError("Cancel not confirmed: no response from the agent within 10 seconds");
    }, 10_000);
    this.#cancels.set(id, { row, timer });
    this.#rebuild();
    try {
      await this.#client.cancel(key);
    } catch (error) {
      if (this.#disposed) return;
      if (this.#cancels.get(id)?.timer === timer) {
        this.#endCancel(id);
        this.#rebuild();
      }
      onError(messageOf(error));
    }
  }

  /**
   * Marks `key` read on this device: the backend is told, and any memory-only
   * unread override for it is dropped. A row that is not in the list is
   * ignored. Rejections go to `onError`, so the row simply stays as it was.
   */
  markRead(key: AgentKeyView, onError: (message: string) => void): void {
    const id = agentKeyId(key);
    const row = this.#rows.get(id);
    if (!row) return;
    this.#unread.delete(id);
    void this.markShown(key, row.resultSerial).catch((error: unknown) => onError(messageOf(error)));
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
    this.#unread.set(agentKeyId(key), {
      activity: row.activity,
      result: row.result,
      resultSerial: row.resultSerial,
    });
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

  /** Regroups the current rows after a device-local change. O(n log n). */
  #rebuild(): void {
    if (this.#disposed) return;
    const rows = this.#viewRows(this.#rawRows);
    this.#set({
      ...this.#snapshot,
      rows,
      groups: groupRows(rows),
      needsInput: needsInputCount(rows),
    });
  }

  #set(next: AgentsSnapshot): void {
    this.#snapshot = next;
    for (const listener of this.#listeners) listener();
  }
}
