// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { CheckCircle, Offline, Power, WarningCircle } from "@/design/icons.tsx";

import type { QuitImpact } from "./quit-impact.ts";

function plural(count: number, singular: string, pluralForm = `${singular}s`): string {
  return `${count} ${count === 1 ? singular : pluralForm}`;
}

export interface QuitDialogProps {
  impact: QuitImpact;
  onKeepRunning: () => void;
  onConfirmQuit: () => void;
}

/**
 * Quit confirmation dialog (spec 10-R13, 25.3).
 *
 * Lists everything that stops on This computer and the honest state of
 * persistent runtimes (tmux / Herdr) on remote hosts. "Keep running" takes
 * initial focus and "Quit tauminus" is the danger button.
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

        <section aria-label="On remote hosts">
          <h3 className="mb-1.5 text-[11px] font-semibold uppercase tracking-wide text-muted">
            On remote hosts
          </h3>
          <ul className="space-y-1.5">
            {impact.keeping.map((host) => (
              <li key={host.hostId} className="flex items-center gap-2">
                <CheckCircle className="shrink-0 text-ok" />
                <span>
                  {host.hostName}: {host.runtime} session keeps running
                </span>
              </li>
            ))}
            {impact.unknown.map((host) => (
              <li key={host.hostId} className="flex items-center gap-2">
                <Offline className="shrink-0 text-muted" />
                <span>
                  {host.hostName}: {host.text}
                </span>
              </li>
            ))}
            {impact.keeping.length === 0 && impact.unknown.length === 0 && (
              <li className="text-muted">No host uses tmux or Herdr</li>
            )}
          </ul>
        </section>
      </div>
    </Dialog>
  );
}
