// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The observed runs of this window, as the views read them: the source's rows
// matched to the live panes by `observedRuns`. It follows the source, the
// layout and each pane's session, and hands out one snapshot per change for
// `useSyncExternalStore`.

import type { ObservedAgentSource } from "@/ipc/observed-agents.ts";
import { type LayoutNode, paneIds, type PaneId } from "@/features/workspace/layout.ts";
import {
  type ObservedRun,
  type ObservedRunRef,
  type PaneBinding,
  observedRuns,
  resolveObserved,
} from "./live-runs.ts";

interface ObservedRunsSnapshot {
  readonly runs: readonly ObservedRun[];
  readonly byPane: ReadonlyMap<PaneId, ObservedRun>;
}

const EMPTY: ObservedRunsSnapshot = { runs: [], byPane: new Map() };

/** What the runs read of a pane's terminal. */
interface RunTerminal {
  readonly sessionId: string | undefined;
  readonly spec: { readonly kind: string };
  getStatus(): { readonly kind: string };
  subscribe(listener: () => void): () => void;
  subscribeSpec(listener: () => void): () => void;
}

/** What the runs read of the workspace: its tabs and their panes' terminals. */
interface RunWorkspace {
  getSnapshot(): { readonly tabs: readonly { readonly id: string; readonly root: LayoutNode }[] };
  terminal(pane: PaneId): RunTerminal | undefined;
  subscribe(listener: () => void): () => void;
}

/** A pane's status while its session may come back under a new id. */
const RECONNECTING = new Set(["cached", "starting"]);

/**
 * The panes of every tab, in tab order then pane order, as the selector
 * reads them. `last` remembers each terminal's last running session, so a
 * pane that reconnects keeps its stale run in view.
 */
function paneBindings(
  workspace: RunWorkspace,
  last: WeakMap<RunTerminal, string> = new WeakMap(),
): PaneBinding[] {
  return workspace.getSnapshot().tabs.flatMap((tab) =>
    paneIds(tab.root).map((pane) => {
      const terminal = workspace.terminal(pane);
      const status = terminal?.getStatus().kind;
      const live = status === "running";
      const sessionId = terminal?.sessionId;
      if (terminal && live && sessionId !== undefined) last.set(terminal, sessionId);
      return {
        tabId: tab.id,
        pane,
        sessionId,
        live,
        away: status === "away",
        lastSessionId:
          terminal && status !== undefined && RECONNECTING.has(status)
            ? last.get(terminal)
            : undefined,
        managed: terminal?.spec.kind === "plain-agent",
      };
    }),
  );
}

export class ObservedRuns {
  readonly #source: ObservedAgentSource;
  readonly #workspace: RunWorkspace;
  readonly #listeners = new Set<() => void>();
  #snapshot = EMPTY;
  /** The snapshot the listeners were last told of; a read alone never moves it. */
  #published = EMPTY;
  readonly #lastSession = new WeakMap<RunTerminal, string>();
  #stops: (() => void)[] = [];
  #terminals = new Map<RunTerminal, () => void>();

  constructor(source: ObservedAgentSource, workspace: RunWorkspace) {
    this.#source = source;
    this.#workspace = workspace;
  }

  get source(): ObservedAgentSource {
    return this.#source;
  }

  subscribe = (listener: () => void): (() => void) => {
    if (this.#listeners.size === 0) this.#attach();
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
      if (this.#listeners.size === 0) this.#detach();
    };
  };

  /**
   * The current runs. Recomputed on each read, O(p + r), and the previous
   * snapshot returned while nothing a view shows changed.
   */
  getSnapshot = (): ObservedRunsSnapshot => {
    const runs = observedRuns(
      this.#source.getRows(),
      paneBindings(this.#workspace, this.#lastSession),
    );
    const before = this.#snapshot.runs;
    if (
      runs.length === before.length &&
      runs.every(
        (run, i) =>
          run.row === before[i]!.row &&
          run.pane === before[i]!.pane &&
          run.tabId === before[i]!.tabId &&
          run.live === before[i]!.live,
      )
    )
      return this.#snapshot;
    this.#snapshot =
      runs.length === 0 ? EMPTY : { runs, byPane: new Map(runs.map((run) => [run.pane, run])) };
    return this.#snapshot;
  };

  /** The run `ref` names, revalidated now; see {@link resolveObserved}. */
  resolve(ref: ObservedRunRef): ObservedRun | undefined {
    return resolveObserved(ref, this.getSnapshot().runs);
  }

  dispose(): void {
    this.#listeners.clear();
    this.#detach();
  }

  #attach(): void {
    this.#published = this.getSnapshot();
    this.#stops = [
      this.#source.subscribe(() => this.#changed()),
      this.#workspace.subscribe(() => {
        this.#watchTerminals();
        this.#changed();
      }),
    ];
    this.#watchTerminals();
  }

  #detach(): void {
    for (const stop of this.#stops) stop();
    this.#stops = [];
    for (const stop of this.#terminals.values()) stop();
    this.#terminals.clear();
  }

  /** Follows each pane's session: a session starts, ends or is replaced. O(p). */
  #watchTerminals(): void {
    const open = new Set<RunTerminal>();
    for (const tab of this.#workspace.getSnapshot().tabs) {
      for (const pane of paneIds(tab.root)) {
        const terminal = this.#workspace.terminal(pane);
        if (!terminal) continue;
        open.add(terminal);
        if (!this.#terminals.has(terminal)) {
          const stopStatus = terminal.subscribe(() => this.#changed());
          const stopSpec = terminal.subscribeSpec(() => this.#changed());
          this.#terminals.set(terminal, () => {
            stopStatus();
            stopSpec();
          });
        }
      }
    }
    for (const [terminal, stop] of this.#terminals) {
      if (open.has(terminal)) continue;
      stop();
      this.#terminals.delete(terminal);
    }
  }

  /**
   * Tells the listeners when the runs differ from what they were last told.
   * A view may read a new snapshot first, from another store's event, so the
   * comparison is with the published one, not the last one read.
   */
  #changed(): void {
    const next = this.getSnapshot();
    if (next === this.#published) return;
    this.#published = next;
    for (const listener of this.#listeners) listener();
  }
}
