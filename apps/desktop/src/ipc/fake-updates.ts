// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Updates for end-to-end tests. Only the `e2e` build loads it. A test sets
// `e2e.tauminus.update` in local storage before the page loads:
// - `"1"`: an update (9.9.9) is available and downloads cleanly.
// - `"offline"`: `check` fails with `connect_failed` (Offline).
// - `"check-failed"`: `check` fails with `protocol_error` (Failed).
// - `"install-failed"`: `check` finds 9.9.9, `install` fails with a signature error.
// Without it this version is the newest. `e2e.tauminus.version` overrides the
// running app version (defaults to `"0.0.0"`).

import { SessionCommandError } from "./sessions.ts";
import type { UpdatesClient } from "./updates.ts";

function runningVersion(storage: Storage | undefined): string {
  return storage?.getItem("e2e.tauminus.version") || "0.0.0";
}

export function fakeUpdates(storage: Storage | undefined): UpdatesClient {
  return {
    version: async () => ({
      current: runningVersion(storage),
      ready: null,
      startupError: null,
      startupUnresolved: false,
    }),
    check: async () => {
      const current = runningVersion(storage);
      const mode = storage?.getItem("e2e.tauminus.update");
      if (mode === "offline") {
        throw new SessionCommandError({
          code: "connect_failed",
          message: "Could not reach github.com",
        });
      }
      if (mode === "check-failed") {
        throw new SessionCommandError({
          code: "protocol_error",
          message: "Release manifest returned HTTP 500",
        });
      }
      if (mode !== "1" && mode !== "install-failed") {
        return { current, update: null };
      }
      return {
        current,
        update: {
          version: "9.9.9",
          current,
          date: null,
          notes: "Faster sync.\nFewer bugs.",
        },
      };
    },
    install: async (progress) => {
      const mode = storage?.getItem("e2e.tauminus.update");
      progress(40);
      if (mode === "install-failed") {
        throw new SessionCommandError({
          code: "protocol_error",
          message: "signature verification failed",
        });
      }
      progress(100);
      storage?.setItem("e2e.tauminus.installed", "9.9.9");
    },
    postpone: async () => {
      storage?.setItem("e2e.tauminus.postponed", "9.9.9");
    },
    restart: async () => {
      storage?.setItem("e2e.tauminus.restarted", "9.9.9");
    },
  };
}
