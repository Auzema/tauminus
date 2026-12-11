// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import { Button } from "@/design/Button.tsx";
import { visibleText } from "@/features/terminal/visible-text.ts";

export function TaskConflictResolution({
  read,
  resolved,
}: {
  read: (approved: string | null) => Promise<string>;
  resolved: () => Promise<void>;
}) {
  const [preview, setPreview] = useState<string>();
  const [error, setError] = useState("");
  const [pending, setPending] = useState(false);
  async function review() {
    setPending(true);
    setError("");
    try {
      if (preview === undefined) setPreview(await read(null));
      else {
        await read(preview);
        setPreview(undefined);
        await resolved();
      }
    } catch (failure) {
      setPreview(undefined);
      setError(failure instanceof Error ? failure.message : "Could not resolve the file.");
    } finally {
      setPending(false);
    }
  }
  return (
    <section aria-label="Conflict resolution">
      {preview !== undefined && (
        <>
          <p>
            Git will stage the exact saved bytes, including line endings, without applying clean
            filters.
          </p>
          <pre className="max-h-56 overflow-auto whitespace-pre-wrap break-all">
            {visibleText(preview, Infinity)}
          </pre>
          <Button disabled={pending} onClick={() => setPreview(undefined)}>
            Cancel resolution
          </Button>
        </>
      )}
      <Button disabled={pending} onClick={() => void review()}>
        {preview === undefined ? "Review saved resolution" : "Mark resolved"}
      </Button>
      {error && <p role="alert">{error}</p>}
    </section>
  );
}
