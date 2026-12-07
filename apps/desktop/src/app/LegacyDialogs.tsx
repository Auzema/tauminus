// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Temporary. The old dialogs render here until each moves into the new
// design; M9-12 deletes this file with the bridge.

import { useSyncExternalStore } from "react";

import { FilesView } from "@/features/files/FilesView.tsx";
import { HistoryDialog } from "@/features/history/HistoryDialog.tsx";
import { RecordingsDialog } from "@/features/recording/RecordingsDialog.tsx";
import { SerialDialog } from "@/features/serial/SerialDialog.tsx";
import { SyncDialog } from "@/features/sync/SyncDialog.tsx";
import { CapturesDialog } from "@/features/triggers/CapturesDialog.tsx";
import { TriggersDialog } from "@/features/triggers/TriggersDialog.tsx";

import type { AppShell } from "./shell.ts";

/** The old dialogs, each mounted while the bridge says it is open. */
export function LegacyDialogs({ shell }: { shell: AppShell }) {
  const { legacy } = shell;
  const { open, files } = useSyncExternalStore(legacy.subscribe, legacy.getState);
  const savedHosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot).view
    .hosts;
  const close = (dialog: Parameters<typeof legacy.close>[0]) => () => legacy.close(dialog);

  return (
    <>
      {open.has("history") && shell.history && (
        <HistoryDialog
          client={shell.history}
          hosts={savedHosts}
          onClose={close("history")}
          onInsert={(command) => shell.insertText(command)}
          onCopy={(text) => shell.copyText(text)}
          onUnlock={(retry) => shell.unlockVaultThen(retry)}
        />
      )}
      {files && shell.files && (
        <FilesView
          store={files.store}
          client={shell.files}
          hostLabel={files.host.label}
          onClose={() => shell.closeFiles()}
        />
      )}
      {open.has("serial") && shell.serial && (
        <SerialDialog
          client={shell.serial}
          onOpen={(port) => shell.openSerial(port)}
          onClose={close("serial")}
        />
      )}
      {open.has("recordings") && shell.recordings && (
        <RecordingsDialog
          client={shell.recordings}
          onClose={close("recordings")}
          onUnlock={(retry) => shell.unlockVaultThen(retry)}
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
