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
import type { AgentInputConfirmationView } from "@/ipc/index.ts";

interface SendNotesDialogProps {
  noteCount?: number;
  title?: string;
  formatted: string;
  targets: readonly ProjectAgentTarget[];
  defaultHostLabel?: string | undefined;
  defaultProjectName?: string | undefined;
  onSend: (
    targetPaneId: string,
    confirmation?: AgentInputConfirmationView,
  ) => Promise<UserSendOutcome>;
  onSent: (cleanupError?: string) => void;
  onClose: () => void;
  canCancelPending?: boolean;
}

export function SendNotesDialog({
  noteCount,
  title,
  formatted,
  targets,
  defaultHostLabel,
  defaultProjectName,
  onSend,
  onSent,
  onClose,
  canCancelPending = false,
}: SendNotesDialogProps) {
  const [chosenPaneId, setChosenPaneId] = useState<string | undefined>(targets[0]?.paneId);
  const [sending, setSending] = useState(false);
  const [error, setError] = useState("");
  const [confirmation, setConfirmation] = useState<AgentInputConfirmationView>();

  const selected = targets.find((target) => target.paneId === chosenPaneId) ?? targets[0];
  const hostLabel = selected?.hostLabel ?? defaultHostLabel ?? "This computer";
  const projectName = selected?.projectName ?? defaultProjectName ?? "";
  const countLabel =
    noteCount === undefined ? "context" : noteCount === 1 ? "1 note" : `${String(noteCount)} notes`;
  const actionLabel = title ? "Send to agent" : "Send notes";
  const chat = selected?.receiver?.kind === "chat";
  const options = targets.map((target) => ({
    value: target.paneId,
    label: `${target.title} (${target.statusLabel})`,
  }));

  const handleSend = async () => {
    if (!selected || !formatted || sending) return;
    setSending(true);
    setError("");
    try {
      const outcome = confirmation
        ? await onSend(selected.paneId, confirmation)
        : await onSend(selected.paneId);
      setConfirmation(undefined);
      if (outcome.ok) {
        onSent(outcome.cleanupError);
      } else {
        setConfirmation(outcome.confirmation);
        setError(outcome.reason);
      }
    } catch (failure) {
      setError(
        failure instanceof Error
          ? failure.message
          : title
            ? "Could not send context."
            : "Could not send notes.",
      );
    } finally {
      setSending(false);
    }
  };

  return (
    <Dialog
      size="md"
      title={title ?? `Send ${countLabel}`}
      description={
        chat
          ? "Sends the notes as one message in the selected agent chat."
          : `Pastes the ${title ? "context" : "notes"} into the selected agent session without pressing Enter.`
      }
      dismissBlocked={sending && !canCancelPending ? actionLabel : undefined}
      onClose={onClose}
      footer={
        <>
          <Button disabled={sending && !canCancelPending} onClick={onClose}>
            Cancel
          </Button>
          <Button
            variant="primary"
            busy={sending}
            disabled={!selected || formatted.length === 0}
            {...(!selected ? { reason: "Open an agent session in this project first" } : {})}
            onClick={() => void handleSend()}
          >
            {confirmation ? "Confirm paste into " + selected?.title : actionLabel}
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
                setConfirmation(undefined);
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
            <span>
              {chat ? "Message" : "Paste"} preview ({countLabel})
            </span>
          </div>
          <pre
            aria-label={title ? "Context preview" : "Formatted notes preview"}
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
