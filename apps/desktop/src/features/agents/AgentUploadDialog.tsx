// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState } from "react";
import type { Workbench } from "@/app/workbench.ts";
import type { ProjectAgentTarget } from "@/features/inspector/diff-note-delivery.ts";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { visibleText } from "@/features/terminal/visible-text.ts";
import type { AgentInputConfirmationView } from "@/ipc/index.ts";

export function AgentUploadDialog({
  shell,
  project,
  destination,
  target,
}: {
  shell: Workbench;
  project: string;
  destination: { host: string | null; root: string };
  target: ProjectAgentTarget;
}) {
  const [status, setStatus] = useState("");
  const [error, setError] = useState("");
  const [path, setPath] = useState("");
  const [transfer, setTransfer] = useState<number>();
  const [complete, setComplete] = useState(false);
  const [busy, setBusy] = useState(false);
  const [confirmation, setConfirmation] = useState<AgentInputConfirmationView>();
  const pending = useRef(false);
  const files = shell.files;

  useEffect(() => {
    if (transfer === undefined || !files) return undefined;
    let active = true;
    let timer: ReturnType<typeof setTimeout>;
    const poll = async () => {
      try {
        const rows = await files.transfers();
        if (!active) return;
        const row = rows.find((r) => r.id === transfer);
        if (!row || row.destination !== path)
          throw new Error("The transfer result is unavailable.");
        if (row.resume?.kind === "chooseFile") {
          const cause = row.status.kind === "failed" ? row.status.reason : "Upload paused";
          throw new Error(cause + ". The upload connection closed. Choose the file again.");
        }
        if (row.status.kind === "failed") throw new Error(row.status.reason);
        if (row.status.kind === "cancelled") {
          setTransfer(undefined);
          setPath("");
          setStatus("");
          return;
        }
        if (row.status.kind === "completed") {
          setComplete(true);
          setStatus("");
          setTransfer(undefined);
          return;
        }
        setStatus(row.status.kind === "paused" ? "Paused in the transfer queue" : "Uploading");
        timer = setTimeout(() => void poll(), 250);
      } catch (cause) {
        if (active) {
          setError(cause instanceof Error ? cause.message : "Could not verify the upload.");
          setStatus("");
          setTransfer(undefined);
        }
      }
    };
    void poll();
    return () => {
      active = false;
      clearTimeout(timer);
    };
  }, [files, transfer, path]);

  const copyPath = async () => {
    try {
      await shell.terminalTools.writeClipboardText(path);
      setStatus("");
      shell.toast("Upload path copied");
    } catch {
      setStatus("Clipboard unavailable. Select the upload location to copy it manually.");
    }
  };

  const act = async () => {
    if (pending.current || transfer !== undefined || !files?.uploadForAgent) return;
    pending.current = true;
    setBusy(true);
    setError("");
    try {
      if (complete) {
        const sent = await shell.agentContext.sendAgentContext(project, target, path, confirmation);
        if (!sent.ok) {
          setConfirmation(sent.confirmation);
          throw new Error(sent.reason);
        }
        shell.toast("Uploaded and pasted " + visibleText(path));
        shell.agentContext.closeAgentContext();
      } else {
        setPath("");
        const current = shell.projects.getSnapshot().projects.find((p) => p.id === project);
        if (
          current?.host !== destination.host ||
          current.path !== destination.root ||
          !shell.diffNotes
            .targets(project)
            .some(
              (candidate) =>
                candidate.paneId === target.paneId && candidate.sessionId === target.sessionId,
            )
        )
          throw new Error("The selected host, project or agent changed.");
        const upload = await files.uploadForAgent(project, destination.host);
        if (upload) {
          setPath(upload[1]);
          setTransfer(upload[0]);
        }
      }
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Could not upload the file.");
    } finally {
      pending.current = false;
      setBusy(false);
    }
  };

  return (
    <Dialog
      title="Upload file for agent"
      size="md"
      onClose={() => shell.agentContext.closeAgentContext()}
      dismissBlocked={busy ? "Waiting for the current action" : undefined}
      footer={
        <>
          <Button onClick={() => shell.agentContext.closeAgentContext()} disabled={busy}>
            Close
          </Button>
          {complete && (
            <Button onClick={() => void copyPath()} disabled={busy}>
              Copy path
            </Button>
          )}
          <Button
            variant="primary"
            onClick={() => void act()}
            busy={busy}
            disabled={transfer !== undefined}
          >
            {confirmation
              ? "Confirm paste into " + target.title
              : complete
                ? "Paste path"
                : "Choose file"}
          </Button>
        </>
      }
    >
      <dl className="diff-send-target">
        <div>
          <dt>Target host</dt>
          <dd>{visibleText(target.hostLabel)}</dd>
        </div>
        <div>
          <dt>Target project</dt>
          <dd>{visibleText(target.projectName)}</dd>
        </div>
        <div>
          <dt>Target session</dt>
          <dd>{visibleText(target.title)}</dd>
        </div>
        {path && (
          <div>
            <dt>Upload location</dt>
            <dd>{visibleText(path)}</dd>
          </div>
        )}
      </dl>
      <p>
        {complete
          ? "Paste path inserts the upload location without pressing Enter. If the session refuses the paste, use Copy path."
          : "Choose a file up to 100 MiB."}
      </p>
      {status && <output>{status}</output>}
      {error && <p role="alert">{error}</p>}
    </Dialog>
  );
}
