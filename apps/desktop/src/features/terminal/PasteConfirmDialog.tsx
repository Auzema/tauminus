// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";

import type { PasteRequest } from "./paste.ts";
import { visibleText } from "./visible-text.ts";

interface PasteConfirmDialogProps {
  request: PasteRequest;
  /** Target host label (e.g. saved host name or "This computer"). */
  host: string;
  /** Target project path or name, when the pane belongs to one. */
  project?: string | undefined;
  /** Target tab name, when known. */
  tab?: string | undefined;
  onAnswer: (paste: boolean) => void;
}

/**
 * Confirms a multi-line paste before sending it to the terminal (spec 8-R9, 25.9).
 * Shows the target host, project and tab along with the exact text. Cancel has
 * focus so a reflexive Enter cancels; Escape cancels too.
 */
export function PasteConfirmDialog({
  request,
  host,
  project,
  tab,
  onAnswer,
}: PasteConfirmDialogProps) {
  const shownHost = visibleText(host);
  const title = `Paste ${request.lines} lines?`;
  return (
    <Dialog
      size="confirmation"
      title={title}
      destructive
      onClose={() => onAnswer(false)}
      footer={
        <>
          <Button onClick={() => onAnswer(false)}>Cancel</Button>
          <Button variant="primary" onClick={() => onAnswer(true)}>
            Paste
          </Button>
        </>
      }
    >
      <div data-testid="paste-dialog">
        <p data-testid="paste-target" className="mb-2 text-xs text-muted">
          Target: <strong className="text-foreground">{shownHost}</strong>
          {project ? (
            <>
              {" "}
              / <span className="text-foreground">{visibleText(project)}</span>
            </>
          ) : null}
          {tab ? (
            <>
              {" "}
              / <span className="text-foreground">{visibleText(tab)}</span>
            </>
          ) : null}
        </p>
        <pre
          data-testid="paste-text"
          className="max-h-48 overflow-auto rounded-lg border border-line bg-terminal p-2.5 font-mono text-xs break-all whitespace-pre-wrap"
        >
          {visibleText(request.text, Number.POSITIVE_INFINITY)}
        </pre>
        <p className="mt-3">Each line runs as it arrives.</p>
      </div>
    </Dialog>
  );
}
