// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import { onGitRefresh } from "@/ipc/git-refresh.ts";
import { useEffect, useRef, useState } from "react";
import type {
  GitClient,
  GitDiffScopeSpec,
  GitDiffContentView,
  GitDiffHunkView,
} from "@/ipc/git.ts";

export function GitDiffTab({
  git,
  project,
  path,
  scope = "head",
  openFile,
  location,
}: {
  git: GitClient;
  project: string;
  path: string;
  scope?: GitDiffScopeSpec;
  openFile?: () => void;
  location?: string;
}) {
  type Summary =
    | Exclude<GitDiffContentView, { kind: "patch" }>
    | Omit<Extract<GitDiffContentView, { kind: "patch" }>, "hunks">;
  const [content, setContent] = useState<Summary>();
  const hunks = useRef<GitDiffHunkView[]>([]);
  const [error, setError] = useState("");
  const [metadata, setMetadata] = useState<string[]>([]);
  const [wide, setWide] = useState(false);
  const root = useRef<HTMLElement>(null);
  const body = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const el = root.current;
    if (!el) return undefined;
    const observer = new ResizeObserver(([entry]) => {
      if (entry) setWide(entry.contentRect.width >= 760);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);
  useEffect(() => {
    let ticket = 0;
    const read = () => {
      const current = ++ticket;
      void git
        .diff(project, path, scope === "head" ? "tabHead" : scope)
        .then((value) => {
          if (current === ticket) {
            const next = value.content;
            setMetadata(value.metadata ?? []);
            hunks.current = next.kind === "patch" ? next.hunks : [];
            setContent(next.kind === "patch" ? { kind: "patch", stats: next.stats } : next);
            setError("");
          }
        })
        .catch((failure: unknown) => {
          if (current !== ticket) return;
          if (failure instanceof Error && "code" in failure && failure.code === "git_file_absent") {
            hunks.current = [];
            setMetadata([]);
            setContent({ kind: "empty" });
            setError("");
          } else {
            setError(failure instanceof Error ? failure.message : "Diff unavailable.");
          }
        });
    };
    read();
    const off = onGitRefresh((id) => {
      if (id === project) read();
    });
    return () => {
      ticket++;
      off();
    };
  }, [git, project, path, scope]);

  useEffect(() => {
    const el = body.current;
    if (!el || content?.kind !== "patch") return undefined;
    const cancel = new AbortController();
    void import("./diff-editor.ts")
      .then((m) => m.mountDiff(el, hunks.current, path, wide, cancel.signal))
      .catch((e: unknown) => {
        if (!cancel.signal.aborted) setError(e instanceof Error ? e.message : "Diff unavailable.");
      });
    return () => {
      cancel.abort();
      el.replaceChildren();
    };
  }, [content, path, wide]);
  const stats = content && "stats" in content ? content.stats : undefined;
  return (
    <section ref={root} className="git-diff-tab" aria-label={"Diff for " + path}>
      <header className="git-diff-head">
        <strong>
          {location && location + " / "}
          {path}
        </strong>
        <span>
          {scope === "staged"
            ? "Staged diff"
            : scope === "unstaged"
              ? "Working tree diff"
              : "Working tree \u2194 HEAD"}
        </span>
        {stats && !stats.binary && (
          <span>
            +{stats.additions} {"\u2212"}
            {stats.deletions}
          </span>
        )}
        {openFile && <button onClick={openFile}>Open file</button>}
      </header>
      {!error && metadata.length > 0 && <pre aria-label="File changes">{metadata.join("\n")}</pre>}
      {error ? (
        <p role="alert">{error}</p>
      ) : !content ? (
        <p>Loading diff...</p>
      ) : content.kind === "patch" ? (
        <div
          className="git-diff-body"
          aria-label={wide ? "Side by side diff" : "Unified diff"}
          ref={body}
        />
      ) : content.kind === "conflicted" ? (
        <p role="alert">Conflict: edit the file to remove the markers, then stage.</p>
      ) : (
        <p>
          {content.kind === "empty"
            ? scope === "head"
              ? "No changes. It matches HEAD."
              : scope === "staged"
                ? "No staged changes. The index matches HEAD."
                : "No working tree changes. It matches the index."
            : content.kind === "binary"
              ? "Binary file."
              : "Diff exceeds the display limit."}
        </p>
      )}
    </section>
  );
}
