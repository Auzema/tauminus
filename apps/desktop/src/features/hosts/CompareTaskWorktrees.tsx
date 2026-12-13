// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useMemo, useState } from "react";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Field, TextInput } from "@/design/Field.tsx";
import { Select } from "@/design/Select.tsx";
import type { Workbench } from "@/app/workbench.ts";
import { TaskFileReview } from "./TaskFileReview.tsx";
import { visibleText } from "@/features/terminal/visible-text.ts";
import type { GitStatusEntryView, GitStatusView } from "@/ipc/git.ts";
import type {
  GitCommittedFileView,
  ProjectView,
  TaskCheckoutSelection,
  TaskWorktreeView,
} from "@/ipc/projects.ts";
import { messageOf } from "./hosts-store.ts";
import type { ProjectsStore } from "./projects-store.ts";

type Comparison = Awaited<ReturnType<ProjectsStore["taskCommittedDiff"]>>;

/** Loads one committed file when it is selected, so a comparison never reads every patch. */
function CommittedFilePreview({
  shell,
  hostId,
  selection,
  base,
  comparison,
  path,
}: {
  shell: Workbench;
  hostId: string | null;
  selection: TaskCheckoutSelection;
  base: string;
  comparison: Comparison;
  path: string;
}) {
  const [read, setRead] = useState<{ file?: GitCommittedFileView; error?: string }>({});
  useEffect(() => {
    let current = true;
    void shell.projects.taskCommittedFile(selection, base, path).then(
      (file) => {
        if (current) setRead({ file });
      },
      (error: unknown) => {
        if (current) setRead({ error: messageOf(error) });
      },
    );
    return () => {
      current = false;
    };
  }, [shell.projects, selection, base, path]);
  if (read.error) return <p role="alert">{read.error}</p>;
  if (!read.file) return <output>Reading {visibleText(path)}…</output>;
  if (read.file.mergeBase !== comparison.mergeBase || read.file.head !== comparison.head)
    return <p role="alert">The branch changed. Refresh the comparison.</p>;
  if (read.file.preview.kind === "unavailable")
    return <p role="alert">{read.file.preview.reason}</p>;
  return (
    <TaskFileReview
      hostId={hostId}
      shell={shell}
      selection={selection}
      head={read.file.head}
      path={path}
      scope="head"
      comparison={{ base, mergeBase: read.file.mergeBase, file: read.file.preview.file }}
    />
  );
}

function CheckoutResult({
  shell,
  hostId,
  selection,
  base,
}: {
  shell: Workbench;
  hostId: string | null;
  selection: TaskCheckoutSelection;
  base: string;
}) {
  const reads = shell.projects;
  const [status, setStatus] = useState<GitStatusView>();
  const [statusError, setStatusError] = useState<string>();
  const [committed, setCommitted] = useState<Comparison>();
  const [committedPath, setCommittedPath] = useState<string>();
  const [commitError, setCommitError] = useState<string>();
  const [file, setFile] = useState<GitStatusEntryView>();
  useEffect(() => {
    let current = true;
    void reads.taskStatus(selection).then(
      (value) => {
        if (current) setStatus(value);
      },
      (error: unknown) => {
        if (current) setStatusError(messageOf(error));
      },
    );
    if (base)
      void reads.taskCommittedDiff(selection, base).then(
        (value) => {
          if (current) setCommitted(value);
        },
        (error: unknown) => {
          if (current) setCommitError(messageOf(error));
        },
      );
    return () => {
      current = false;
    };
  }, [reads, selection, base]);
  const shown = committedPath ?? committed?.files.find((entry) => !entry.unavailable)?.path;
  return (
    <section aria-label={selection.branch}>
      <h3>{selection.branch}</h3>
      <code className="break-all">{selection.path}</code>
      {statusError ? (
        <p role="alert">{statusError}</p>
      ) : !status ? (
        <output>Reading worktree…</output>
      ) : (
        <>
          {status.branch.oid && (
            <p>
              HEAD <code>{status.branch.oid}</code>
            </p>
          )}
          {status.stale && <output>Cached status</output>}
          {status.truncated && <output>Git returned a partial list of changes.</output>}
          {!status.truncated && !status.entries.length && <p>No working tree or staged changes.</p>}
          <ul>
            {status.entries.map((entry) => (
              <li key={JSON.stringify([entry.path, entry.staged])}>
                <Button
                  size="sm"
                  disabled={!entry.exactPath}
                  aria-pressed={file === entry}
                  onClick={() => setFile(entry)}
                >
                  {entry.path} · {entry.staged ? "Staged" : "Working tree"} · {entry.state}
                </Button>
              </li>
            ))}
          </ul>
          {file && (
            <TaskFileReview
              hostId={hostId}
              key={JSON.stringify([file.path, file.staged])}
              shell={shell}
              selection={selection}
              head={status.stale ? null : status.branch.oid}
              path={file.path}
              scope={file.staged ? "staged" : "unstaged"}
            />
          )}
        </>
      )}
      {base && (
        <div>
          <h4>Committed changes against {base}</h4>
          {commitError ? (
            <p role="alert">{commitError}</p>
          ) : committed === undefined ? (
            <output>Reading committed changes…</output>
          ) : (
            <>
              {!committed.files.length && <p>No committed changes relative to the base.</p>}
              {committed.truncated &&
                (committed.totalKnown ? (
                  <output>
                    Showing the first {committed.files.length} of {committed.totalFiles} changed
                    files.
                  </output>
                ) : (
                  <output>
                    Showing the first {committed.files.length} files. More changed files exist.
                  </output>
                ))}
              <ul aria-label="Committed files">
                {committed.files.map((entry, index) => (
                  <li key={String(index) + entry.path}>
                    {entry.unavailable ? (
                      <span>
                        {visibleText(entry.path)}: {entry.unavailable}
                      </span>
                    ) : (
                      <Button
                        aria-pressed={shown === entry.path}
                        onClick={() => setCommittedPath(entry.path)}
                      >
                        {visibleText(entry.path)}
                      </Button>
                    )}
                  </li>
                ))}
              </ul>
              {shown !== undefined && (
                <CommittedFilePreview
                  key={shown}
                  shell={shell}
                  hostId={hostId}
                  selection={selection}
                  base={base}
                  comparison={committed}
                  path={shown}
                />
              )}
            </>
          )}
        </div>
      )}
    </section>
  );
}

export function CompareTaskWorktrees({
  project,
  entries,
  shell,
  onClose,
}: {
  project: Pick<ProjectView, "id" | "path" | "host">;
  entries: readonly TaskWorktreeView[];
  shell: Workbench;
  onClose: () => void;
}) {
  const choices = useMemo(
    () =>
      entries.flatMap((entry) =>
        entry.identity
          ? [
              {
                projectId: project.id,
                projectPath: project.path,
                path: entry.path,
                branch: entry.branch,
                identity: entry.identity,
              },
            ]
          : [],
      ),
    [project.id, project.path, entries],
  );
  const [keys, setKeys] = useState(() =>
    choices.slice(0, 2).map((choice) => JSON.stringify(choice)),
  );
  const [input, setInput] = useState("");
  const [comparison, setComparison] = useState({ base: "", revision: 0 });
  return (
    <Dialog
      title="Compare task worktrees"
      size="lg"
      onClose={onClose}
      footer={<Button onClick={onClose}>Close</Button>}
    >
      <form
        onSubmit={(event) => {
          event.preventDefault();
          setComparison({ base: input.trim(), revision: comparison.revision + 1 });
        }}
      >
        <Field
          label="Base branch for committed changes"
          hint="Leave empty to compare working trees."
        >
          {(control) => (
            <TextInput
              {...control}
              value={input}
              onChange={(event) => setInput(event.target.value)}
              maxLength={255}
            />
          )}
        </Field>
        <Button type="submit">Refresh comparison</Button>
      </form>
      <div className="grid gap-4 md:grid-cols-2">
        {keys.map((key, index) => {
          const selected = choices.find((entry) => JSON.stringify(entry) === key);
          return (
            <div className="min-w-0" key={index === 0 ? "first" : "second"}>
              <Field label={index === 0 ? "First worktree" : "Second worktree"}>
                {(control) => (
                  <Select
                    {...control}
                    value={key}
                    options={choices
                      .map((choice) => ({ value: JSON.stringify(choice), label: choice.branch }))
                      .filter((choice) => choice.value !== keys[1 - index])}
                    onChange={(next) =>
                      setKeys((prev) => prev.map((value, i) => (i === index ? next : value)))
                    }
                  />
                )}
              </Field>
              {!selected && (
                <p role="alert">The selected checkout changed. Choose a worktree again.</p>
              )}
              {selected && (
                <CheckoutResult
                  key={JSON.stringify([project.host, selected, comparison])}
                  hostId={project.host}
                  selection={selected}
                  shell={shell}
                  base={comparison.base}
                />
              )}
            </div>
          );
        })}
      </div>
    </Dialog>
  );
}
