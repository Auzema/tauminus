// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useSyncExternalStore } from "react";
import type { AppShell } from "@/app/shell.ts";
import type { HostView } from "@/ipc/index.ts";

/** Telnet and Mosh have no shared link. Their open panes supply the connection evidence. */
export function useHostSessions(shell: AppShell, host: HostView | undefined) {
  const id = host?.id;
  const protocol = host?.protocol;
  const subscribe = useCallback(
    (listener: () => void) =>
      id !== undefined && protocol !== undefined && protocol !== "ssh"
        ? shell.watchHostSessions(id, protocol, listener)
        : () => {},
    [shell, id, protocol],
  );
  return useSyncExternalStore(subscribe, () =>
    id !== undefined && protocol !== undefined && protocol !== "ssh"
      ? shell.hostSessions(id, protocol)
      : undefined,
  );
}
