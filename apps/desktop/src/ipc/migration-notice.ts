// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { commands } from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

/**
 * The notice for settings this build dropped from `hosts.json` (ADR 0044):
 * the words to show once, and the call that keeps it from showing again.
 */
export interface MigrationNoticeClient {
  /** The notice to show, with the identity it was read as, or `null`. */
  get(): Promise<MigrationNotice | null>;
  /**
   * Dismisses the notice that was shown, by the identity it came with. A
   * newer notice that replaced it since is not dismissed: it was never seen.
   */
  dismiss(shown: NoticeRef): Promise<void>;
}

/** Which notice a reply holds: its identity and generation, sent back to dismiss it. */
export interface NoticeRef {
  identity: string;
  generation: string;
}

/** The words of the notice, and the notice they belong to. */
export interface MigrationNotice extends NoticeRef {
  text: string;
}

export const tauriMigrationNotice: MigrationNoticeClient = {
  async get() {
    const result = await commands.migrationNoticeGet();
    if (result.status === "error") throw new SessionCommandError(result.error);
    return result.data;
  },
  async dismiss(shown) {
    const result = await commands.migrationNoticeDismiss({
      identity: shown.identity,
      generation: shown.generation,
    });
    if (result.status === "error") throw new SessionCommandError(result.error);
  },
};
