// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { commands } from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

/**
 * The notice for settings this build dropped from `hosts.json` (ADR 0044):
 * the words to show once, and the call that keeps it from showing again.
 */
export interface MigrationNoticeClient {
  /** The notice to show, or `null`. */
  get(): Promise<string | null>;
  dismiss(): Promise<void>;
}

export const tauriMigrationNotice: MigrationNoticeClient = {
  async get() {
    const result = await commands.migrationNoticeGet();
    if (result.status === "error") throw new SessionCommandError(result.error);
    return result.data;
  },
  async dismiss() {
    const result = await commands.migrationNoticeDismiss();
    if (result.status === "error") throw new SessionCommandError(result.error);
  },
};
