// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// An in-memory ObservedAgentSource for tests and the `e2e` build. It replays
// the recorded observer streams of `observed-agent-fixtures.ts`; it is no
// model of the #1047 store and skips its watermark and gap handling.

import type { ObservedAgentChangeView, ObservedAgentView } from "./bindings.ts";
import { OBSERVED_AGENT_FIXTURES } from "./observed-agent-fixtures.ts";
import type { ObservedAgentSource } from "./observed-agents.ts";

type ObservedFixtureName = "replacement" | "stale" | "managed-takeover" | "reconnect";

export class FakeObservedAgents implements ObservedAgentSource {
  #rows: readonly ObservedAgentView[] = [];
  readonly #listeners = new Set<() => void>();

  getRows = (): readonly ObservedAgentView[] => this.#rows;

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  /**
   * An upsert replaces a row of a lower revision or adds one; a removal
   * drops it. A badge is a pane's, not a run's: the rows stay.
   */
  apply(change: ObservedAgentChangeView): void {
    if (change.kind === "badge") return;
    const id = change.kind === "upsert" ? change.row.observationId : change.observationId;
    const at = this.#rows.findIndex((row) => row.observationId === id);
    if (change.kind === "removed") {
      if (at < 0) return;
      this.#set(this.#rows.toSpliced(at, 1));
      return;
    }
    if (at < 0) this.#set([...this.#rows, change.row]);
    else if (change.row.revision > this.#rows[at]!.revision)
      this.#set(this.#rows.with(at, change.row));
  }

  /** Puts `row` in, whatever revision it had: a test's direct state. */
  put(row: ObservedAgentView): void {
    const at = this.#rows.findIndex((item) => item.observationId === row.observationId);
    this.#set(at < 0 ? [...this.#rows, row] : this.#rows.with(at, row));
  }

  remove(observationId: string): void {
    this.apply({ kind: "removed", seq: 0, observationId });
  }

  /**
   * Replays a recorded stream, up to `upTo` changes. `sessions` maps the
   * fixture's session ids to the panes' own, so a run lands in a real pane.
   */
  replay(name: ObservedFixtureName, sessions: Record<number, string> = {}, upTo?: number): void {
    const fixture = OBSERVED_AGENT_FIXTURES.find((item) => item.name === name);
    if (!fixture) throw new Error(`no observed fixture ${name}`);
    for (const change of fixture.changes.slice(0, upTo)) {
      this.apply(
        change.kind === "upsert"
          ? {
              ...change,
              row: {
                ...change.row,
                sessionId:
                  sessions[Number.parseInt(change.row.sessionId, 16)] ?? change.row.sessionId,
              },
            }
          : change,
      );
    }
  }

  reset(): void {
    this.#set([]);
  }

  #set(rows: readonly ObservedAgentView[]): void {
    this.#rows = rows;
    for (const listener of this.#listeners) listener();
  }
}

/** The one source the `e2e` build and its tests drive. */
export const fakeObservedAgents = new FakeObservedAgents();

/** What the `e2e` build puts on `window` for Playwright to drive observed runs. */
interface ObservedTestHook {
  readonly source: FakeObservedAgents;
  /** Each tab's panes' session ids, in tab order then pane order; `null` before a session. */
  readonly paneSessions: () => (string | null)[][];
}

declare global {
  var tauminusObserved: ObservedTestHook | undefined;
}

/** Exposes the fake to Playwright; only the `e2e` build calls this. */
export function exposeObservedForTests(paneSessions: () => (string | null)[][]): void {
  globalThis.tauminusObserved = { source: fakeObservedAgents, paneSessions };
}
