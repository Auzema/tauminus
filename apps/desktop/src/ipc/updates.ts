// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Channel } from "@tauri-apps/api/core";

import {
  type ReadyUpdateView,
  type UpdateCheckView,
  type UpdateStatusView,
  type UpdateView,
  commands,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type { ReadyUpdateView, UpdateCheckView, UpdateStatusView, UpdateView };

/** New versions from the project's releases, signed with its key (ADR 0033). */
export interface UpdatesClient {
  /** The running application's installed version and any recovered staged update. */
  version(): Promise<UpdateStatusView>;
  /** Always reports the running version, plus a newer release when one exists. */
  check(): Promise<UpdateCheckView>;
  /**
   * Downloads, checks and prepares the version `check` last found without
   * restarting; `progress` hears each whole percent downloaded.
   */
  install(progress: (percent: number) => void): Promise<void>;
  /** Marks the prepared update to be applied on the next start (Later). */
  postpone(): Promise<void>;
  /** Restarts into the update that `install` finished preparing. */
  restart(): Promise<void>;
}

export const tauriUpdates: UpdatesClient = {
  async version() {
    return await commands.updateVersion();
  },
  async check() {
    const result = await commands.updateCheck();
    if (result.status === "error") throw new SessionCommandError(result.error);
    return result.data;
  },
  async install(progress) {
    const channel = new Channel<number>();
    channel.onmessage = progress;
    const result = await commands.updateInstall(channel);
    if (result.status === "error") throw new SessionCommandError(result.error);
  },
  async postpone() {
    const result = await commands.updatePostpone();
    if (result.status === "error") throw new SessionCommandError(result.error);
  },
  async restart() {
    const result = await commands.updateRestart();
    if (result.status === "error") throw new SessionCommandError(result.error);
  },
};
