// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import type { GitStatusView } from "@/ipc/git.ts";
import { draftStagedMessage } from "@/features/inspector/staged-message.ts";
import { Button } from "@/design/Button.tsx";
import { Field, Textarea } from "@/design/Field.tsx";

export function TaskCommitDraft({ read }: { read: () => Promise<GitStatusView> }) {
  const [draft, setDraft] = useState<string>();
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  async function generate() {
    setPending(true);
    setError("");
    try {
      setDraft(draftStagedMessage(await read()));
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Could not read the staged changes.");
    } finally {
      setPending(false);
    }
  }
  return (
    <section aria-label="Task commit draft">
      {draft === undefined ? (
        <Button busy={pending} disabled={pending} onClick={() => void generate()}>
          Draft commit message
        </Button>
      ) : (
        <>
          <Field label="Task commit message">
            {(control) => (
              <Textarea {...control} value={draft} onChange={(e) => setDraft(e.target.value)} />
            )}
          </Field>
          <Button onClick={() => setDraft(undefined)}>Discard commit draft</Button>
        </>
      )}
      {error && <p role="alert">{error}</p>}
    </section>
  );
}
