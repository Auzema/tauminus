// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import type { ProjectAgentTarget } from "./diff-note-delivery.ts";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Field } from "@/design/Field.tsx";
import { Select } from "@/design/Select.tsx";
import type { UserSendOutcome } from "@/features/terminal/auto-input.ts";
import { visibleText } from "@/features/terminal/visible-text.ts";

export interface SendNotesDialogProps {
  noteCount: number;
  formatted: string;
  targets: readonly ProjectAgentTarget[];
  defaultHostLabel?: string | undefined;
  defaultProjectName?: string | undefined;
  onSend: (targetPaneId: string) => Promise<UserSendOutcome>;
  onSent: (cleanupError?: string) => void;
  onClose: () => void;
}

export function SendNotesDialog({
  noteCount,
  formatted,
  targets,
  defaultHostLabel,
  defaultProjectName,
  onSend,
  onSent,
  onClose,
}: SendNotesDialogProps) {
  const [chosenPaneId, setChosenPaneId] = useState<string | undefined>(targets[0]?.paneId);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState("");

  const selected = targets.find((target) => target.paneId === chosenPaneId) ?? targets[0];
  const hostLabel = selected?.hostLabel ?? defaultHostLabel ?? "This computer";
  const projectName = selected?.projectName ?? defaultProjectName ?? "";
  const countLabel = noteCount === 1 ? "1 note" : `${String(noteCount)} notes`;
  const options = targets.map((target) => ({
    value: target.paneId,
    label: `${target.title} (${target.statusLabel})`,
  }));

  const handleSend = async () => {
    if (!selected || !formatted || sending) return;
    setSending(true);
    setError("");
    try {
      const outcome = await onSend(selected.paneId);
      if (outcome.ok) {
        onSent(outcome.cleanupError);
      } else {
        setError(outcome.reason);
      }
    } catch (failure) {
      setError(failure instanceof Error ? failure.message : "Could not send notes.");
    } finally {
      setSending(false);
    }
  };

  return (
    <Dialog
      size="md"
      title={`Send ${countLabel}`}
      description="Pastes the notes into the selected agent session without pressing Enter."
      dismissBlocked={sending ? "Sending notes" : undefined}
      onClose={onClose}
      footer={
        <>
          <Button disabled={sending} onClick={onClose}>
            Cancel
          </Button>
          <Button
            variant="primary"
            busy={sending}
            disabled={!selected || formatted.length === 0}
            {...(!selected ? { reason: "Open an agent session in this project first" } : {})}
            onClick={() => void handleSend()}
          >
            Send notes
          </Button>
        </>
      }
    >
      <div className="diff-send-dialog" data-testid="send-notes-dialog">
        <dl className="diff-send-target" data-testid="send-notes-target">
          <div>
            <dt>Target host</dt>
            <dd>{visibleText(hostLabel)}</dd>
          </div>
          {projectName ? (
            <div>
              <dt>Target project</dt>
              <dd>{visibleText(projectName)}</dd>
            </div>
          ) : null}
        </dl>
        <Field label="Target session">
          {(control) => (
            <Select
              {...control}
              value={selected?.paneId}
              options={options}
              disabled={targets.length === 0 || sending}
              {...(targets.length === 0
                ? { reason: "No agent sessions are open in this project" }
                : {})}
              placeholder="No agent sessions in this project"
              onChange={(next) => {
                setChosenPaneId(next);
                setError("");
              }}
            />
          )}
        </Field>
        {targets.length === 0 ? (
          <output className="diff-send-empty">No agent sessions are open in this project.</output>
        ) : null}
        <div className="diff-send-preview-wrap">
          <div className="diff-send-preview-head">
            <span>Paste preview ({countLabel})</span>
          </div>
          <pre
            aria-label="Formatted notes preview"
            data-testid="send-notes-preview"
            className="diff-send-preview"
          >
            {visibleText(formatted, Number.POSITIVE_INFINITY)}
          </pre>
        </div>
        {error ? (
          <p role="alert" data-testid="send-notes-error" className="diff-send-error">
            {error}
          </p>
        ) : null}
      </div>
    </Dialog>
  );
}
