// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { MigrationNoticeClient } from "@/ipc/migration-notice.ts";

/**
 * The notice for settings this build dropped (ADR 0044). It is read at start
 * and stays on screen until the user dismisses it: only the dismissal tells
 * the backend, so a window closed first shows it again at the next start.
 */
export class MigrationNoticeStore {
  readonly #client: MigrationNoticeClient;
  readonly #listeners = new Set<() => void>();
  #text: string | undefined;
  #dismissing = false;

  constructor(client: MigrationNoticeClient) {
    this.#client = client;
  }

  readonly subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  /** The words to show, or `undefined`. */
  readonly getSnapshot = (): string | undefined => this.#text;

  /** Reads the notice. A notice that cannot be read is left for the next start. */
  async load(): Promise<void> {
    try {
      const text = await this.#client.get();
      if (text === null || text === this.#text) return;
      this.#text = text;
      this.#emit();
    } catch (error) {
      console.warn("migration notice", error);
    }
  }

  /** Hides the notice and tells the backend once. A failed call keeps it for the next start. */
  async dismiss(): Promise<void> {
    if (this.#text === undefined || this.#dismissing) return;
    this.#dismissing = true;
    this.#text = undefined;
    this.#emit();
    try {
      await this.#client.dismiss();
    } catch (error) {
      console.warn("migration notice", error);
    } finally {
      this.#dismissing = false;
    }
  }

  #emit(): void {
    for (const listener of this.#listeners) listener();
  }
}
