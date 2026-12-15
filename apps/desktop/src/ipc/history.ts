// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type ExitFilterSpec,
  type HistoryHitSpec,
  type HistoryQuerySpec,
  type HistoryRecordSpec,
  type RecordResultSpec,
  commands,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type { ExitFilterSpec, HistoryHitSpec };

/** The command history. Searching needs the vault open (`vault_locked`). */
export interface HistoryClient {
  recentCommands?(host: string): Promise<readonly string[]>;
  /** Records a command, with its full output when it was kept. */
  record(entry: HistoryRecordSpec): Promise<RecordResultSpec>;
  search(query: HistoryQuerySpec): Promise<HistoryHitSpec[]>;
  output(id: number): Promise<string | null>;
  clear(host: string | null): Promise<number>;
  clearSession(session: string): Promise<number>;
  storage(): Promise<string>;
}

type Result<T> = Promise<
  | { status: "ok"; data: T }
  | { status: "error"; error: { code: SessionCommandError["code"]; message: string } }
>;

async function unwrap<T>(result: Result<T>): Promise<T> {
  const outcome = await result;
  if (outcome.status === "error") throw new SessionCommandError(outcome.error);
  return outcome.data;
}

export const tauriHistory: HistoryClient = {
  recentCommands: (host) => unwrap(commands.historyRecentCommands(host)),
  record: (entry) => unwrap(commands.historyRecord(entry)),
  search: (query) => unwrap(commands.historySearch(query)),
  output: (id) => unwrap(commands.historyOutput(id)),
  clear: (host) => unwrap(commands.historyClear(host)),
  clearSession: (session) => unwrap(commands.historyClearSession(session)),
  storage: () => commands.historyStorage(),
};
