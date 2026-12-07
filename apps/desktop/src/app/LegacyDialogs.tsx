// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Temporary. The old dialogs render here until each moves into the new
// design; M9-12 deletes this file with the bridge.

import { useSyncExternalStore } from "react";

import { SerialDialog } from "@/features/serial/SerialDialog.tsx";
import { SyncDialog } from "@/features/sync/SyncDialog.tsx";
import { CapturesDialog } from "@/features/triggers/CapturesDialog.tsx";
import { TriggersDialog } from "@/features/triggers/TriggersDialog.tsx";

import type { AppShell } from "./shell.ts";

/** The old dialogs, each mounted while the bridge says it is open. */
export function LegacyDialogs({ shell }: { shell: AppShell }) {
  const { legacy } = shell;
  const { open } = useSyncExternalStore(legacy.subscribe, legacy.getState);
  const close = (dialog: Parameters<typeof legacy.close>[0]) => () => legacy.close(dialog);

  return (
    <>
      {open.has("serial") && shell.serial && (
        <SerialDialog
          client={shell.serial}
          onOpen={(port) => shell.openSerial(port)}
          onClose={close("serial")}
        />
      )}
      {open.has("triggers") && shell.triggers && (
        <TriggersDialog store={shell.triggers} onClose={close("triggers")} />
      )}
      {open.has("captures") && (
        <CapturesDialog
          store={shell.captures}
          onCopy={(text) => shell.copyText(text)}
          onClose={close("captures")}
        />
      )}
      {open.has("sync") && shell.sync && (
        <SyncDialog
          store={shell.sync}
          onClose={close("sync")}
          onOpenVault={() => {
            legacy.change({ close: ["sync"], refocus: false });
            shell.openVault();
          }}
          onReviewed={(hosts) => shell.syncReviewed(hosts)}
        />
      )}
    </>
  );
}
