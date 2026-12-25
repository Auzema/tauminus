// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Channel } from "@tauri-apps/api/core";

import {
  type CommandError,
  type LifecycleEvent,
  type LifecycleStatus,
  commands,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export { isTauri as hasNativeWindow } from "@tauri-apps/api/core";
export type { LifecycleEvent, LifecycleStatus };

export interface LifecycleClient {
  status(): Promise<LifecycleStatus>;
  watch(onEvent: (event: LifecycleEvent) => void): () => void;
  minimize(): Promise<void>;
  toggleMaximize(): Promise<boolean>;
  requestClose(): Promise<void>;
  restore(): Promise<void>;
  requestQuit(): Promise<void>;
  /** Ends the sessions `end` too, which would go on without the app. */
  confirmQuit(end?: readonly string[]): Promise<void>;
}

async function unwrap<T>(
  call: Promise<{ status: "ok"; data: T } | { status: "error"; error: CommandError }>,
): Promise<T> {
  const result = await call;
  if (result.status === "error") throw new SessionCommandError(result.error);
  return result.data;
}

export const tauriLifecycle: LifecycleClient = {
  status() {
    return commands.appLifecycleStatus();
  },
  watch(onEvent) {
    let active = true;
    const channel = new Channel<LifecycleEvent>();
    channel.onmessage = (event) => {
      if (active) onEvent(event);
    };
    void commands.appLifecycleWatch(channel).catch((error: unknown) => {
      console.warn("lifecycle watch failed", error);
    });
    return () => {
      active = false;
    };
  },
  async minimize() {
    await unwrap(commands.appWindowMinimize());
  },
  toggleMaximize() {
    return unwrap(commands.appWindowToggleMaximize());
  },
  async requestClose() {
    await unwrap(commands.appWindowCloseRequest());
  },
  async restore() {
    await commands.appWindowRestore();
  },
  async requestQuit() {
    await commands.appQuitRequest();
  },
  async confirmQuit(end = []) {
    await commands.appQuitConfirm([...end]);
  },
};
