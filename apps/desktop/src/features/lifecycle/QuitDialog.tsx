// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Power, TerminalMark, WarningCircle } from "@/design/icons.tsx";

import { type QuitImpact, unsavedText } from "./quit-impact.ts";

function plural(count: number, singular: string, pluralForm = `${singular}s`): string {
  return `${count} ${count === 1 ? singular : pluralForm}`;
}

interface QuitDialogProps {
  impact: QuitImpact;
  onKeepRunning: () => void;
  /** `endKept` also ends the terminals that would go on. */
  /** Quits, and ends the terminals given, which go on without the app. */
  onConfirmQuit: (end: QuitImpact["kept"]) => void;
}

/**
 * Quit confirmation dialog (spec 10-R13, 25.3).
 *
 * Lists unsaved editor text that quitting loses, everything that stops
 * on This computer and the terminals that go on without the app. The button
 * that leaves everything as it is takes initial focus. A button is a danger
 * button when it stops something.
 */
export function QuitDialog({ impact, onKeepRunning, onConfirmQuit }: QuitDialogProps) {
  const transfersLoading = impact.transfersStatus.kind === "loading";
  const waiting = transfersLoading
    ? { reason: "Waiting for active SFTP transfers to load" }
    : undefined;
  const keeps = impact.kept.length > 0;
  const stops =
    !keeps ||
    impact.localTabs > 0 ||
    impact.unsavedFiles.length > 0 ||
    impact.activeForwards > 0 ||
    impact.transfersStatus.kind !== "ready" ||
    impact.activeTransfers > 0 ||
    impact.plainSshByHost.length > 0;
  return (
    <Dialog
      size="sm"
      title="Quit tauminus?"
      description={
        keeps
          ? "The terminals below go on without the app. You find them again when you open it."
          : "Closing to the tray keeps everything running. Quitting stops what runs on this computer."
      }
      onClose={onKeepRunning}
      footer={
        <>
          <Button
            {...(stops && { variant: "danger" as const })}
            icon={<Power />}
            disabled={transfersLoading}
            {...waiting}
            onClick={() => onConfirmQuit([])}
          >
            Quit tauminus
          </Button>
          {keeps && (
            <Button
              variant="danger"
              disabled={transfersLoading}
              {...waiting}
              onClick={() => onConfirmQuit(impact.kept)}
            >
              Quit and end terminals
            </Button>
          )}
          <Button variant="primary" data-autofocus onClick={onKeepRunning}>
            {/* Beside terminals that go on, "Keep running" could mean those. */}
            {keeps ? "Cancel" : "Keep running"}
          </Button>
        </>
      }
    >
      <div className="space-y-3 text-[13px]">
        {keeps && (
          <section aria-label="Goes on without the app">
            <h3 className="mb-1.5 text-[11px] font-semibold uppercase tracking-wide text-muted">
              Goes on without the app
            </h3>
            <ul className="space-y-1.5">
              {impact.kept.map((terminal) => (
                <li key={terminal.paneId} className="flex items-center gap-2">
                  <TerminalMark className="shrink-0 text-muted" />
                  <span className="min-w-0 truncate">{terminal.title}</span>
                  {terminal.fullAccess && <span className="shrink-0 text-danger">full access</span>}
                </li>
              ))}
            </ul>
          </section>
        )}
        {stops && (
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
              {(impact.localTabs > 0 || !keeps) && (
                <li className="flex items-center gap-2">
                  <WarningCircle className="shrink-0 text-danger" />
                  <span>{plural(impact.localTabs, "local terminal and agent tab")}</span>
                </li>
              )}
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
                    Could not check active SFTP transfers: {impact.transfersStatus.message}.
                    Quitting may stop active transfers.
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
        )}
      </div>
    </Dialog>
  );
}
