// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import { GitChanges } from "@/design/icons.tsx";

import "./pull-request-draft.css";

/** Mounted per checkout and head. The comparison reads committed Git objects only. */
export function PullRequestDraft({ compare }: { compare: (base: string) => Promise<string> }) {
  const [open, setOpen] = useState(false);
  const [base, setBase] = useState("");
  const [text, setText] = useState<string>();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState("");
  const generate = async () => {
    if (pending || !base.trim()) return;
    setPending(true);
    setError("");
    try {
      setText(await compare(base.trim()));
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : "Could not compare the branches");
    } finally {
      setPending(false);
    }
  };
  return (
    <fieldset aria-label="Pull request draft" className="tm-pr-draft">
      <button
        type="button"
        className="tm-btn tm-btn-secondary tm-btn-sm"
        aria-expanded={open}
        onClick={() => setOpen(!open)}
      >
        <GitChanges aria-hidden="true" />
        <span className="tm-btn-text">Draft pull request</span>
      </button>
      {open && (
        <>
          <label className="tm-field">
            <span className="tm-field-label">Base branch</span>
            <input
              className="tm-input"
              value={base}
              placeholder="main or refs/remotes/origin/main"
              disabled={pending || text !== undefined}
              onChange={(e) => setBase(e.target.value)}
            />
          </label>
          {text === undefined ? (
            <button
              type="button"
              className="tm-btn tm-btn-primary tm-btn-sm"
              disabled={!base.trim() || pending}
              onClick={() => void generate()}
            >
              Generate from committed changes
            </button>
          ) : (
            <>
              <label className="tm-field">
                <span className="tm-field-label">Pull request description</span>
                <textarea
                  className="tm-input tm-textarea"
                  value={text}
                  rows={8}
                  onChange={(e) => setText(e.target.value)}
                />
              </label>
              <button
                type="button"
                className="tm-btn tm-btn-secondary tm-btn-sm"
                onClick={() => setText(undefined)}
              >
                Discard draft and compare again
              </button>
            </>
          )}
          {pending && <output>Comparing branches…</output>}
          {error && <p role="alert">{error}</p>}
        </>
      )}
    </fieldset>
  );
}
