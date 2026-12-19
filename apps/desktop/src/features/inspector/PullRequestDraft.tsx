// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState } from "react";
import { Button } from "@/design/Button.tsx";
import { Field, TextInput, Textarea } from "@/design/Field.tsx";
import { ChevronDown, ChevronRight, GitChanges } from "@/design/icons.tsx";

import "./pull-request-draft.css";

export interface PullRequestEdits {
  open: boolean;
  base: string;
  text: string | undefined;
}

/** Mounted per checkout and head. The comparison reads committed Git objects only. */
export function PullRequestDraft({
  compare,
  value,
  onEdit,
  disabled = false,
}: {
  disabled?: boolean;
  value?: PullRequestEdits | undefined;
  onEdit?: (edits: PullRequestEdits) => void;
  compare: (base: string) => Promise<string>;
}) {
  const [local, setLocal] = useState<PullRequestEdits>({ open: false, base: "", text: undefined });
  const edits = value ?? local;
  const { open, base, text } = edits;
  const change = (patch: Partial<PullRequestEdits>) => (onEdit ?? setLocal)({ ...edits, ...patch });
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const generate = async () => {
    if (pending || !base.trim()) return;
    setPending(true);
    setError("");
    try {
      const generated = await compare(base.trim());
      if (mounted.current) change({ text: generated });
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Could not compare the branches");
    } finally {
      setPending(false);
    }
  };
  return (
    <fieldset
      disabled={disabled}
      aria-label="Pull request draft"
      className="tm-pr-draft tm-form-actions"
    >
      <Button
        variant="ghost"
        size="sm"
        icon={<GitChanges />}
        aria-expanded={open}
        onClick={() => change({ open: !open })}
      >
        Draft pull request {open ? <ChevronDown /> : <ChevronRight />}
      </Button>
      {open && (
        <>
          <Field label="Base branch">
            {(control) => (
              <TextInput
                {...control}
                className="font-mono"
                value={base}
                placeholder="main or refs/remotes/origin/main"
                disabled={pending || text !== undefined}
                onChange={(e) => change({ base: e.target.value })}
              />
            )}
          </Field>
          {text === undefined ? (
            <Button
              variant="primary"
              size="sm"
              reason={pending ? "Comparing branches" : "Enter a base branch"}
              disabled={!base.trim() || pending}
              onClick={() => void generate()}
            >
              Generate from committed changes
            </Button>
          ) : (
            <>
              <Field label="Pull request description">
                {(control) => (
                  <Textarea
                    {...control}
                    value={text}
                    rows={8}
                    onChange={(e) => change({ text: e.target.value })}
                  />
                )}
              </Field>
              <Button size="sm" onClick={() => change({ text: undefined })}>
                Discard draft and compare again
              </Button>
            </>
          )}
          {pending && <output>Comparing branches…</output>}
          {error && <p role="alert">{error}</p>}
        </>
      )}
    </fieldset>
  );
}
