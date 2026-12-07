// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useId, useState } from "react";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { TextInput } from "@/design/Field.tsx";
import type { ApprovalView, GuardDecisionView } from "@/ipc/guard.ts";

interface Props {
  call: ApprovalView;
  hostName: string | undefined;
  project: string | undefined;
  agentName: string;
  count: number;
  onReply: (decision: GuardDecisionView, typed: string | null) => Promise<void>;
  onClose: () => void;
}

/** Mount anew for each request so that consent never carries to the next call. */
export function HeldCallDialog({
  call,
  count,
  hostName,
  project,
  agentName,
  onReply,
  onClose,
}: Props) {
  const fieldId = useId();
  const [typed, setTyped] = useState("");
  const [sending, setSending] = useState(false);
  const [error, setError] = useState("");
  const host = hostName ?? call.hostId;
  const matches = !call.confirmRequired || Boolean(hostName && typed === hostName);
  const reply = async (decision: GuardDecisionView) => {
    if (sending || (decision === "allow" && !matches)) return;
    setSending(true);
    setError("");
    try {
      await onReply(decision, decision === "allow" && call.confirmRequired ? typed : null);
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSending(false);
    }
  };
  return (
    <Dialog
      title={call.confirmRequired ? "Run on production?" : "Allow this tool call?"}
      label="Review held tool call"
      size="sm"
      className="tm-held-call"
      onClose={onClose}
      dismissBlocked={sending ? "Waiting for the guard" : undefined}
      footer={
        <>
          <Button data-autofocus disabled={sending} onClick={() => void reply("deny")}>
            Deny
          </Button>
          <Button
            variant="danger"
            disabled={sending || !matches}
            {...(!matches && {
              reason: hostName ? `Type ${host} to confirm` : "The saved host name is unavailable",
            })}
            onClick={() => void reply("allow")}
          >
            {call.confirmRequired ? `Allow on ${host}` : "Allow"}
          </Button>
        </>
      }
    >
      <p>{agentName} asks to run this tool call. It is held until you confirm.</p>
      <p className="my-2">
        Host <strong>{host}</strong>
        {project && (
          <>
            {" "}
            · Project <strong>{project}</strong>
          </>
        )}
      </p>
      <pre className="max-h-48 overflow-auto rounded-lg border border-line bg-terminal p-2.5 font-mono text-xs break-all whitespace-pre-wrap">
        {call.command}
      </pre>
      {call.cwd && <p className="mt-2 break-all text-muted">Working directory {call.cwd}</p>}
      {count > 1 && <p className="mt-2">{count} calls waiting</p>}
      {call.confirmRequired && (
        <label htmlFor={fieldId} className="tm-field mt-3">
          <span>
            Type <strong>{host}</strong> to confirm
          </span>
          <TextInput
            id={fieldId}
            aria-label="Type the host name to confirm"
            value={typed}
            autoComplete="off"
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            onChange={(event) => setTyped(event.target.value)}
          />
        </label>
      )}
      {error && (
        <p role="alert" className="mt-2 text-danger">
          {error}
        </p>
      )}
    </Dialog>
  );
}
