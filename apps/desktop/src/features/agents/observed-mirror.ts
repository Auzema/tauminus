// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type {
  ObservedAgentChangeView,
  ObservedAgentSnapshotView,
  ObservedAgentView,
} from "@/ipc/index.ts";

/** What {@link ObservedMirror.apply} did with a change. */
type Applied = "applied" | "ignored" | "needsSnapshot";

/**
 * Observed runs and badges rebuilt from a snapshot and the numbered
 * changes after it, by the stream contract of ADR 0051: the same rules as
 * the Rust `ObservationMirror`.
 *
 * - A change at or below the watermark is already known, and is dropped.
 * - The next change applies; one above it means changes were lost.
 * - An upsert of an older revision, or of a generation its pane has left,
 *   is dropped, also after the run's removal, so a late upsert never brings
 *   an exited run back.
 * - A pane shows one run: a newer run replaces any other in its pane.
 */
export class ObservedMirror {
  #watermark: number | undefined;
  #rows = new Map<string, ObservedAgentView>();
  #badges = new Map<string, string>();
  /** The newest generation seen per session, kept past a row's removal. */
  #generations = new Map<string, number>();

  /** The number of the last change applied; `undefined` until a snapshot loads. */
  get watermark(): number | undefined {
    return this.#watermark;
  }

  load(snapshot: ObservedAgentSnapshotView): void {
    this.#rows = new Map(snapshot.rows.map((row) => [row.observationId, row]));
    this.#badges = new Map(snapshot.badges.map((badge) => [badge.sessionId, badge.cliId]));
    // Generations the snapshot shows; older ones seen before still apply.
    for (const row of snapshot.rows) this.#seen(row.sessionId, row.generation);
    this.#watermark = snapshot.watermark;
  }

  /** Changes were lost: nothing applies until the next snapshot. */
  lost(): void {
    this.#watermark = undefined;
  }

  /** Drops every run and badge; nothing applies until the next snapshot. */
  clear(): void {
    this.#watermark = undefined;
    this.#rows.clear();
    this.#badges.clear();
  }

  apply(change: ObservedAgentChangeView): Applied {
    const watermark = this.#watermark;
    if (watermark === undefined) return "needsSnapshot";
    if (change.seq <= watermark) return "ignored";
    if (change.seq !== watermark + 1) {
      this.#watermark = undefined;
      return "needsSnapshot";
    }
    this.#watermark = change.seq;
    if (change.kind === "removed") {
      this.#rows.delete(change.observationId);
    } else if (change.kind === "badge") {
      if (change.cliId === null) this.#badges.delete(change.sessionId);
      else this.#badges.set(change.sessionId, change.cliId);
    } else {
      const { row } = change;
      const old = this.#rows.get(row.observationId);
      const left = (this.#generations.get(row.sessionId) ?? 0) > row.generation;
      if ((old && old.revision >= row.revision) || left) return "ignored";
      this.#seen(row.sessionId, row.generation);
      for (const [id, other] of this.#rows)
        if (id !== row.observationId && other.sessionId === row.sessionId) this.#rows.delete(id);
      this.#rows.set(row.observationId, row);
    }
    return "applied";
  }

  /** Ordered by observation id. */
  rows(): ObservedAgentView[] {
    return [...this.#rows.values()].toSorted((a, b) =>
      a.observationId.length === b.observationId.length
        ? a.observationId.localeCompare(b.observationId)
        : a.observationId.length - b.observationId.length,
    );
  }

  /** The run a session's pane shows, if any. */
  run(sessionId: string): ObservedAgentView | undefined {
    for (const row of this.#rows.values()) if (row.sessionId === sessionId) return row;
    return undefined;
  }

  /** The product a session's pane shows a badge for, if any. */
  badge(sessionId: string): string | undefined {
    return this.#badges.get(sessionId);
  }

  /** Ordered by session. */
  badges(): { sessionId: string; cliId: string }[] {
    return [...this.#badges]
      .map(([sessionId, cliId]) => ({ sessionId, cliId }))
      .toSorted((a, b) => (a.sessionId < b.sessionId ? -1 : 1));
  }

  #seen(sessionId: string, generation: number): void {
    if ((this.#generations.get(sessionId) ?? 0) < generation)
      this.#generations.set(sessionId, generation);
  }
}
