// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import { Button } from "@/design/Button.tsx";
import { Field, TextInput } from "@/design/Field.tsx";
import { visibleText } from "@/features/terminal/visible-text.ts";

export function TaskBranchActions({
  run,
  hostLabel,
}: {
  run: (branch: string | null, approved: string | null) => Promise<string>;
  /** The SSH host whose repository the actions change, or none for this computer. */
  hostLabel?: string | undefined;
}) {
  const [mode, setMode] = useState<"merge" | "push">();
  const [branch, setBranch] = useState("");
  const [preview, setPreview] = useState<string>();
  const [pending, setPending] = useState(false);
  const [message, setMessage] = useState("");
  const select = (next: typeof mode) => {
    setMode(next);
    setPreview(undefined);
    setBranch("");
    setMessage("");
  };
  async function review() {
    if (!mode || pending) return;
    setPending(true);
    setMessage("");
    try {
      const outcome = await run(mode === "merge" ? branch : null, preview ?? null);
      if (preview === undefined) setPreview(outcome);
      else {
        select(undefined);
        setMessage(mode === "merge" ? "Integration branch advanced." : "Remote branch updated.");
      }
    } catch (cause) {
      setPreview(undefined);
      setMessage(cause instanceof Error ? cause.message : "Git could not complete the operation.");
    } finally {
      setPending(false);
    }
  }
  return (
    <section aria-label="Task branch actions">
      <Button disabled={pending} onClick={() => select("merge")}>
        Merge task branch
      </Button>
      <Button disabled={pending} onClick={() => select("push")}>
        Push task branch
      </Button>
      {mode && (
        <>
          {mode === "merge" && (
            <Field
              label={hostLabel ? `Integration branch on ${hostLabel}` : "Local integration branch"}
            >
              {(control) => (
                <TextInput
                  {...control}
                  value={branch}
                  disabled={pending || preview !== undefined}
                  onChange={(e) => setBranch(e.target.value)}
                />
              )}
            </Field>
          )}
          {preview !== undefined && (
            <pre className="max-h-56 overflow-auto whitespace-pre-wrap break-all">
              {visibleText(preview, Infinity)}
            </pre>
          )}
          <Button disabled={pending} onClick={() => select(undefined)}>
            Cancel {mode}
          </Button>
          <Button
            busy={pending}
            disabled={pending || (mode === "merge" && !branch)}
            onClick={() => void review()}
          >
            {preview === undefined
              ? mode === "merge"
                ? "Review merge"
                : "Review push"
              : mode === "merge"
                ? "Confirm merge"
                : "Confirm push"}
          </Button>
        </>
      )}
      {message && <output>{message}</output>}
    </section>
  );
}
