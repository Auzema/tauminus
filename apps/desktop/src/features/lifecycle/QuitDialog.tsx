// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Power, WarningCircle } from "@/design/icons.tsx";

import { type QuitImpact, unsavedText } from "./quit-impact.ts";

function plural(count: number, singular: string, pluralForm = `${singular}s`): string {
  return `${count} ${count === 1 ? singular : pluralForm}`;
}

interface QuitDialogProps {
  impact: QuitImpact;
  onKeepRunning: () => void;
  onConfirmQuit: () => void;
}

/**
 * Quit confirmation dialog (spec 10-R13, 25.3).
 *
 * Lists unsaved editor text that quitting loses and everything that stops
 * on This computer. "Keep running" takes initial focus and "Quit tauminus"
 * is the danger button.
 */
export function QuitDialog({ impact, onKeepRunning, onConfirmQuit }: QuitDialogProps) {
  const transfersLoading = impact.transfersStatus.kind === "loading";
  return (
    <Dialog
      size="sm"
      title="Quit tauminus?"
      description="Closing to the tray keeps everything running. Quitting stops what runs on this computer."
      onClose={onKeepRunning}
      footer={
        <>
          <Button
            variant="danger"
            icon={<Power />}
            disabled={transfersLoading}
            {...(transfersLoading ? { reason: "Waiting for active SFTP transfers to load" } : {})}
            onClick={onConfirmQuit}
          >
            Quit tauminus
          </Button>
          <Button variant="primary" data-autofocus onClick={onKeepRunning}>
            Keep running
          </Button>
        </>
      }
    >
      <div className="space-y-3 text-[13px]">
        <section aria-label="Stops on This computer">
          <h3 className="mb-1.5 text-[11px] font-semibold uppercase tracking-wide text-muted">
            Stops on This computer
          </h3>
          <ul className="space-y-1.5">
            {impact.unsavedFiles.map((file) => (
              <li key={file.projectId} className="flex items-center gap-2">
                <WarningCircle className="shrink-0 text-danger" />
                <span className="min-w-0 break-words">{unsavedText(file)}</span>
              </li>
            ))}
            <li className="flex items-center gap-2">
              <WarningCircle className="shrink-0 text-danger" />
              <span>{plural(impact.localTabs, "local terminal and agent tab")}</span>
            </li>
            {impact.activeForwards > 0 && (
              <li className="flex items-center gap-2">
                <WarningCircle className="shrink-0 text-danger" />
                <span>{plural(impact.activeForwards, "active port forward")}</span>
              </li>
            )}
            {impact.transfersStatus.kind === "loading" && (
              <li className="flex items-center gap-2 text-muted">
                <WarningCircle className="shrink-0 text-muted" />
                <span>Checking active SFTP transfers…</span>
              </li>
            )}
            {impact.transfersStatus.kind === "error" && (
              <li className="flex items-center gap-2">
                <WarningCircle className="shrink-0 text-danger" />
                <span>
                  Could not check active SFTP transfers: {impact.transfersStatus.message}. Quitting
                  may stop active transfers.
                </span>
              </li>
            )}
            {impact.transfersStatus.kind === "ready" && impact.activeTransfers > 0 && (
              <li className="flex items-center gap-2">
                <WarningCircle className="shrink-0 text-danger" />
                <span>{plural(impact.activeTransfers, "running SFTP transfer")}</span>
              </li>
            )}
            {impact.plainSshByHost.map((entry) => (
              <li key={entry.hostId} className="flex items-center gap-2">
                <WarningCircle className="shrink-0 text-danger" />
                <span>
                  {plural(entry.count, "plain SSH session")} on {entry.hostName}
                </span>
              </li>
            ))}
          </ul>
        </section>
      </div>
    </Dialog>
  );
}
