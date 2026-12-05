// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import type { GitClient, GitDiffScopeSpec, GitDiffView } from "@/ipc/git.ts";
export function GitDiffTab({
  git,
  project,
  path,
  scope,
}: {
  git: GitClient;
  project: string;
  path: string;
  scope: GitDiffScopeSpec;
}) {
  const [diff, setDiff] = useState<GitDiffView>();
  const [error, setError] = useState("");
  useEffect(() => {
    let current = true;
    void git
      .diff(project, path, scope)
      .then((value) => {
        if (current) setDiff(value);
      })
      .catch((e: unknown) => {
        if (current) setError(e instanceof Error ? e.message : "Diff unavailable.");
      });
    return () => {
      current = false;
    };
  }, [git, project, path, scope]);
  const content = diff?.content;
  return (
    <section className="git-diff-tab" aria-label={"Diff for " + path}>
      <h2>{path}</h2>
      <p>{scope === "staged" ? "Staged" : "Working tree"} diff</p>
      {error ? (
        <p role="alert">{error}</p>
      ) : !content ? (
        <p>Loading diff...</p>
      ) : content.kind === "patch" ? (
        <pre>
          {content.hunks
            .map((h) =>
              [
                h.header,
                ...h.lines.map(
                  (line) =>
                    (line.kind === "addition" ? "+" : line.kind === "deletion" ? "-" : " ") +
                    line.text,
                ),
              ].join("\n"),
            )
            .join("\n")}
        </pre>
      ) : (
        <p>
          {
            {
              empty: "No differences.",
              binary: "Binary file.",
              conflicted: "Merge conflict.",
              tooLarge: "Diff exceeds the display limit.",
            }[content.kind]
          }
        </p>
      )}
    </section>
  );
}
