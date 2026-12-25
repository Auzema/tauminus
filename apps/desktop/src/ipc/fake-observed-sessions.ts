// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type {
  ObservedAgentChangeView,
  ObservedAgentEventView,
  ObservedAgentSnapshotView,
  ObservedSessionsClient,
  ObserverCapabilityView,
  PaneDetectorView,
} from "./sessions.ts";

const EMPTY: ObservedAgentSnapshotView = { watermark: 0, rows: [], badges: [] };

/**
 * An in-memory observer for tests and the `e2e` build: a test sets what
 * the backend holds and sends events by hand, as the fake producer (#1044)
 * does for the Rust hub. By default it is the shipped switch: every pane
 * is the legacy path's and nothing is observed.
 */
export class FakeObservedSessions implements ObservedSessionsClient {
  /** The snapshot the next {@link snapshot} returns. */
  current: ObservedAgentSnapshotView = EMPTY;
  local: ObserverCapabilityView = { status: "unsupported", reason: "disabled" };
  /** Claims by session; a session not listed has none. */
  readonly detectors = new Map<string, PaneDetectorView>();
  readonly calls = { watch: 0, snapshot: 0, release: [] as number[], capability: 0, detector: 0 };
  /** While set, a snapshot waits for {@link releaseSnapshot}. */
  holdSnapshots = false;
  failSnapshot = false;
  #next = 0;
  readonly #listeners = new Map<number, (event: ObservedAgentEventView) => void>();
  #held: (() => void)[] = [];

  watch(onEvent: (event: ObservedAgentEventView) => void): Promise<number> {
    this.calls.watch += 1;
    const id = this.#next++;
    this.#listeners.set(id, onEvent);
    return Promise.resolve(id);
  }

  async snapshot(): Promise<ObservedAgentSnapshotView> {
    this.calls.snapshot += 1;
    if (this.holdSnapshots) await new Promise<void>((resume) => this.#held.push(resume));
    if (this.failSnapshot) throw new Error("snapshot failed");
    return structuredClone(this.current);
  }

  /** Lets every held snapshot read {@link current} as it is now. */
  releaseSnapshot(): void {
    const held = this.#held;
    this.#held = [];
    for (const resume of held) resume();
  }

  release(subscription: number): Promise<void> {
    this.calls.release.push(subscription);
    this.#listeners.delete(subscription);
    return Promise.resolve();
  }

  capability(hostId: string | null): Promise<ObserverCapabilityView> {
    this.calls.capability += 1;
    return Promise.resolve(
      hostId === null || this.local.status === "unsupported"
        ? this.local
        : { status: "unsupported", reason: "remote" },
    );
  }

  detector(sessionId: string): Promise<PaneDetectorView | null> {
    this.calls.detector += 1;
    if (this.local.status === "unsupported" && this.local.reason === "disabled")
      return Promise.resolve({ detector: "legacy", reason: "disabled" });
    return Promise.resolve(this.detectors.get(sessionId) ?? null);
  }

  /** Subscriptions still live. */
  get subscribers(): number {
    return this.#listeners.size;
  }

  /** Sends `changes` as one event to every live subscription. */
  send(...changes: ObservedAgentChangeView[]): void {
    this.emit({ kind: "changes", changes });
  }

  emit(event: ObservedAgentEventView): void {
    for (const listener of this.#listeners.values()) listener(structuredClone(event));
  }

  /**
   * Turns the observer on for This computer, as a passive hub whose local
   * backend is supported.
   */
  passive(): this {
    this.local = { status: "supported" };
    return this;
  }
}
