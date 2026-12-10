// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { commands, type CommandError, type PollProvider, type PollTarget } from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";
export type { PollProvider, PollTarget } from "./bindings.ts";

async function read<T>(
  call: Promise<{ status: "ok"; data: T } | { status: "error"; error: CommandError }>,
): Promise<T> {
  const result = await call;
  if (result.status === "error") throw new SessionCommandError(result.error);
  return result.data;
}

export const polling = {
  target: (provider: PollProvider) => read(commands.pollingTarget(provider)),
  configure: (provider: PollProvider, target: PollTarget | null) =>
    read(commands.pollingConfigure(provider, target)),
  next: (provider: PollProvider) => read(commands.pollingNext(provider)),
};
