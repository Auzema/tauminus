// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type FullOutputSpec,
  type GridSize,
  type OutputFormatSpec,
  type OutputUsageSpec,
  type OutputWatchSpec,
  commands,
} from "./bindings.ts";
import { receiveRecording } from "./recordings.ts";
import { SessionCommandError } from "./sessions.ts";

export type { FullOutputSpec, OutputFormatSpec, OutputUsageSpec };

/**
 * Each command's full output, kept with its history entry (ADR 0048). The
 * backend decides which panes keep it; an output is named only by the
 * history entry that claimed it. Reading needs the vault open.
 */
export interface CommandOutputsClient {
  /** Keeps the pane's commands' output from the next one, when it may. */
  watch(session: string, size: GridSize): Promise<OutputWatchSpec>;
  /**
   * Sends output `id` to `onChunk` as `format`, in order; whether it was
   * whole (`false`: it stops where a crash cut it).
   */
  read(
    id: string,
    format: OutputFormatSpec,
    onChunk: (bytes: Uint8Array<ArrayBuffer>) => void,
  ): Promise<boolean>;
  usage(): Promise<OutputUsageSpec>;
  /** Deletes every full output; how many files went. */
  clear(): Promise<number>;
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

export const tauriCommandOutputs: CommandOutputsClient = {
  watch: (session, size) => unwrap(commands.commandOutputWatch(session, size)),
  read: async (id, format, onChunk) => {
    const done = await receiveRecording(
      (channel) => unwrap(commands.commandOutputRead(id, format, channel)),
      (buffer) => {
        // The zero-length message ends the read.
        if (buffer.byteLength === 0) return true;
        onChunk(new Uint8Array(buffer));
        return false;
      },
      () => true,
    );
    return done.complete;
  },
  usage: () => unwrap(commands.commandOutputsUsage()),
  clear: () => unwrap(commands.commandOutputsClear()),
};
