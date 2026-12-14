// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useEffectEvent, useMemo, useRef, useState } from "react";

import { TaskServicePort } from "./TaskServicePort.tsx";
import { CompareTaskWorktrees } from "./CompareTaskWorktrees.tsx";
import { PullRequestDraft } from "@/features/inspector/PullRequestDraft.tsx";
import { TaskFileReview } from "./TaskFileReview.tsx";
import { TaskCommitDraft } from "./TaskCommitDraft.tsx";
import { TaskBranchActions } from "./TaskBranchActions.tsx";
import { TaskConflictResolution } from "./TaskConflictResolution.tsx";
import type { GitStatusView, GitStatusEntryView } from "@/ipc/git.ts";
import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Field, TextInput } from "@/design/Field.tsx";
import type { ProjectView, TaskWorktreeView } from "@/ipc/projects.ts";
import { messageOf } from "./hosts-store.ts";
import { projectKey } from "./tree-state.ts";

type TaskDialogProps = {
  shell: Workbench;
  project: ProjectView;
  onClose: () => void;
  revealInTree?: boolean;
};

export function TaskWorktreesDialog(props: TaskDialogProps) {
  const [selection, setSelection] = useState<ProjectView>();
  const project = selection ?? props.project;
  return (
    <TaskWorktreesForm
      key={JSON.stringify([project.id, project.host, project.path])}
      {...props}
      project={project}
      chooseProject={setSelection}
    />
  );
}

function TaskWorktreesForm({
  shell,
  project,
  onClose,
  revealInTree = false,
  chooseProject,
}: TaskDialogProps & { chooseProject: (target: ProjectView) => void }) {
  const projects = shell.projects.getSnapshot().projects.filter((p) => !p.home);
  const hosts = shell.hosts.getSnapshot().view.hosts;
  const hostLabel =
    project.host === null
      ? "This computer"
      : (shell.hosts.getSnapshot().view.hosts.find((host) => host.id === project.host)?.label ??
        project.host);
  const [remoteSetup, setRemoteSetup] = useState<[string, string[][] | null]>();
  const [setupError, setSetupError] = useState<string>();
  const [entries, setEntries] = useState<TaskWorktreeView[]>();
  // The keyed form owns one list. A mutation can settle between a CLI read
  // and React rendering its result, so keep the accepted rows synchronously.
  const latestEntries = useRef<TaskWorktreeView[]>([]);
  const pendingRead = useRef<Promise<TaskWorktreeView[]> | undefined>(undefined);
  const [comparing, setComparing] = useState(false);
  const [input, setInput] = useState("");
  const [setupPlan, setSetupPlan] = useState<{
    id: string;
    path: string;
    name: string;
    origin: string;
    commands: string[][];
    readError?: string;
  }>();
  const [setupOutcome, setSetupOutcome] = useState<{ path: string; error: string | null }>();
  const activeProject = useRef<ProjectView | undefined>(project);
  useEffect(() => {
    activeProject.current = project;
    return () => {
      activeProject.current = undefined;
    };
  }, [project]);
  const [removing, setRemoving] = useState<TaskWorktreeView>();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string>();
  const [inspectPath, setInspectPath] = useState<string>();
  const [recoveryPath, setRecoveryPath] = useState<string>();
  const publish = (trees: TaskWorktreeView[]) => {
    if (!shell.projects.publishTaskWorktrees(project, trees)) return;
    latestEntries.current = trees;
    setEntries(trees);
    if (revealInTree) shell.tree.setOpen(projectKey(project.id), true);
  };
  const received = useEffectEvent(publish);
  useEffect(() => {
    let active = true;
    let changed = false;
    const refresh = async (read: () => Promise<TaskWorktreeView[]>) => {
      const previous = pendingRead.current;
      const request = read().catch((failure) => {
        if (!previous) throw failure;
        // A failed notification does not supersede a usable mutation result.
        if (active && request === pendingRead.current) setError(messageOf(failure));
        return previous;
      });
      pendingRead.current = request;
      try {
        const trees = await request;
        if (active && request === pendingRead.current) received(trees);
      } catch (failure) {
        if (active && request === pendingRead.current) setError(messageOf(failure));
      } finally {
        if (request === pendingRead.current) pendingRead.current = undefined;
      }
    };
    const unsubscribe = shell.projects.onTaskWorktreesChanged((id, read) => {
      if (id !== project.id) return;
      changed = true;
      void refresh(read);
    });
    const load = async () => {
      // A newer Git list can replace the initial read, never the SSH review.
      if (project.host !== null) {
        try {
          const reviewed = await shell.projects.worktreeSetup(
            project.id,
            project.path,
            project.host,
          );
          if (!active) return;
          setRemoteSetup(reviewed);
        } catch (failure) {
          if (active) setSetupError(messageOf(failure));
          return;
        }
      }
      if (!changed) await refresh(() => shell.projects.taskWorktrees(project.id));
    };
    void load();
    return () => {
      active = false;
      unsubscribe();
    };
  }, [shell, project.id, project.path, project.host]);
  const name = /^[a-z0-9][a-z0-9_-]{0,63}$/i.test(input) ? input : undefined;
  const stillSelected = (id: string, path: string) =>
    activeProject.current?.id === id && activeProject.current.path === path;
  const create = async (plan: NonNullable<typeof setupPlan>, runSetup: boolean) => {
    if (!entries || !stillSelected(plan.id, plan.path)) return;
    setPending(true);
    setError(undefined);
    try {
      const [added, failure] = runSetup
        ? await shell.projects.createWorktreeWithSetup(
            plan.id,
            plan.path,
            plan.name,
            [plan.origin, plan.commands],
            ...(project.host === null ? [] : [project.host]),
          )
        : ([
            await shell.projects.createWorktree(
              plan.id,
              plan.path,
              plan.name,
              plan.origin,
              ...(project.host === null ? [] : [project.host]),
            ),
            null,
          ] as const);
      if (!stillSelected(plan.id, plan.path)) return;
      const previous = pendingRead.current;
      const includeCreated = (rows: TaskWorktreeView[]) =>
        rows.some((entry) => entry.path === added.path) ? rows : [...rows, added];
      publish(includeCreated(latestEntries.current));
      // Keep recovery on the shared read so the tree can finish it after
      // close. A newer observation supersedes both the read and its fallback.
      if (previous) {
        shell.projects.taskWorktreesChanged(project.id, () =>
          shell.projects.taskWorktrees(project.id).catch(() => previous.then(includeCreated)),
        );
      }
      setSetupPlan(undefined);
      if (runSetup) setSetupOutcome({ path: added.path, error: failure });
      else onClose();
    } catch (failure) {
      if (stillSelected(plan.id, plan.path)) {
        setSetupPlan(undefined);
        setError(messageOf(failure));
      }
    } finally {
      if (stillSelected(plan.id, plan.path)) setPending(false);
    }
  };
  const setupReason =
    project.host !== null && !remoteSetup
      ? (setupError ?? "Checking worktree setup over SSH...")
      : undefined;
  const readyToCreate = !!entries && !pending && setupReason === undefined;
  const reviewCreate = async () => {
    if (!readyToCreate || !name) return;
    setPending(true);
    setError(undefined);
    setInspectPath(undefined);
    const plan = {
      id: project.id,
      path: project.path,
      name,
      commands: [] as string[][],
      origin: "",
    };
    try {
      const [origin, commands] =
        remoteSetup ?? (await shell.projects.worktreeSetup(plan.id, plan.path));
      plan.origin = origin;
      if (commands === null) {
        if (stillSelected(plan.id, plan.path))
          setSetupPlan({
            ...plan,
            readError: "The Git configuration contains an invalid setup declaration.",
          });
        return;
      }
      plan.commands = commands;
      if (!stillSelected(plan.id, plan.path)) return;
      if (!plan.commands.length) {
        await create(plan, false);
        return;
      }
      setSetupPlan(plan);
    } catch (failure) {
      if (stillSelected(plan.id, plan.path)) setError(messageOf(failure));
    } finally {
      if (stillSelected(plan.id, plan.path)) setPending(false);
    }
  };
  const cancelRemoval = () => {
    setRemoving(undefined);
    setError(undefined);
    setInspectPath(undefined);
  };
  const remove = async () => {
    if (!entries || !removing || pending) return;
    setPending(true);
    setError(undefined);
    setInspectPath(undefined);
    setRecoveryPath(undefined);
    let kept: string | undefined;
    try {
      kept = await shell.projects.removeWorktree(project, removing);
      setRecoveryPath(kept);
    } catch (failure) {
      setError(messageOf(failure));
      setInspectPath(removing.path);
    }

    if (!stillSelected(project.id, project.path)) return;
    const previous = pendingRead.current;
    const selected = (entry: TaskWorktreeView) =>
      entry.path === removing.path && entry.branch === removing.branch;
    const afterRemoval = (rows: TaskWorktreeView[]) =>
      kept === undefined
        ? rows
        : rows.filter(
            (entry) =>
              !selected(entry) ||
              (entry.identity && removing.identity && entry.identity !== removing.identity),
          );
    if (kept !== undefined) publish(afterRemoval(latestEntries.current));
    // Only a successful Git list can replace a pending CLI snapshot. Keep
    // recovery on the request so a later failed notification can use it too.
    const read = shell.projects.taskWorktrees(project.id);
    const request = read.catch(async () => {
      const rows = previous
        ? await previous.catch(() => latestEntries.current)
        : latestEntries.current;
      return afterRemoval(rows);
    });
    pendingRead.current = request;
    const current = () =>
      request === pendingRead.current && stillSelected(project.id, project.path);
    try {
      const registered = await read;
      if (current() && !registered.some(selected)) setRemoving(undefined);
    } catch (failure) {
      if (kept !== undefined && current()) {
        setError(
          `Worktree removed. Reopen Task worktrees to refresh the list. ${messageOf(failure)}`,
        );
        // The tree must be able to finish the filtered read after Close.
        // Share the pending result without issuing another Git request.
        if (previous) shell.projects.taskWorktreesChanged(project.id, () => request);
      }
    } finally {
      if (kept !== undefined) setRemoving(undefined);
      setPending(false);
    }
    // A refused removal must still allow Cancel while an older list is pending.
    const rows = await request;
    if (current()) {
      pendingRead.current = undefined;
      publish(rows);
    }
  };
  const alert = error && (
    <div role="alert">
      <p>{error}</p>
      {inspectPath && (
        <p>
          Inspect the original folder <code className="break-all">{inspectPath}</code> before
          retrying.
        </p>
      )}
    </div>
  );

  if (setupOutcome) {
    return (
      <Dialog
        title="Worktree created"
        size="sm"
        onClose={onClose}
        footer={<Button onClick={onClose}>Close</Button>}
      >
        <p>
          <code className="break-all">{setupOutcome.path}</code>
        </p>
        {setupOutcome.error ? (
          <p role="alert">
            Setup stopped. {setupOutcome.error} The checkout and any changes remain.
          </p>
        ) : (
          <output>Setup completed successfully.</output>
        )}
      </Dialog>
    );
  }
  if (setupPlan && setupPlan.id === project.id && setupPlan.path === project.path) {
    return (
      <Dialog
        title="Set up the new worktree?"
        size="sm"
        onClose={() => setSetupPlan(undefined)}
        dismissBlocked={pending ? "Worktree creation is in progress" : undefined}
        footer={
          <>
            <Button disabled={pending} onClick={() => setSetupPlan(undefined)}>
              Cancel
            </Button>
            <Button disabled={pending} onClick={() => void create(setupPlan, false)}>
              Create without setup
            </Button>
            {!setupPlan.readError && (
              <Button
                variant="primary"
                disabled={pending}
                onClick={() => void create(setupPlan, true)}
              >
                Create and run setup
              </Button>
            )}
          </>
        }
      >
        <p>
          Branch <code>task/{setupPlan.name}</code> in{" "}
          <code className="break-all">
            {setupPlan.path}-task-{setupPlan.name}
          </code>{" "}
          on <code>{hostLabel}</code>.
        </p>
        {setupPlan.readError ? (
          <p role="alert">Could not read project setup. {setupPlan.readError}</p>
        ) : (
          <>
            <p>
              These commands come from this repository’s local Git configuration. They will run in
              order with your account’s access to files and programs.
            </p>
            <pre className="whitespace-pre-wrap break-all" aria-label="Setup commands">
              <code>
                {setupPlan.commands
                  .map((argv) =>
                    JSON.stringify(argv).replace(
                      /[^ -~]/g,
                      (c) => "\\u" + c.charCodeAt(0).toString(16).padStart(4, "0"),
                    ),
                  )
                  .join("\n")}
              </code>
            </pre>
          </>
        )}
      </Dialog>
    );
  }
  if (comparing && entries) {
    return (
      <CompareTaskWorktrees
        project={project}
        shell={shell}
        entries={entries}
        onClose={() => setComparing(false)}
      />
    );
  }
  if (removing) {
    return (
      <Dialog
        title="Remove task worktree?"
        size="sm"
        destructive
        onClose={cancelRemoval}
        dismissBlocked={pending ? "Git is removing the worktree" : undefined}
        footer={
          <>
            <Button disabled={pending} onClick={cancelRemoval}>
              Cancel
            </Button>
            <Button
              variant="danger"
              disabled={pending}
              busy={pending}
              onClick={() => void remove()}
            >
              Remove worktree
            </Button>
          </>
        }
      >
        <p>
          Remove the checkout at <code className="break-all">{removing.path}</code>?
        </p>
        <p>
          The branch <code className="break-all">{removing.branch}</code> and its commits are kept.
          Git must verify that there are no uncommitted changes, untracked files, or ignored files.
        </p>
        <p>
          The checkout moves to a private folder as a detached Git worktree, with its index intact.
        </p>
        {alert}
      </Dialog>
    );
  }

  return (
    <Dialog
      title={`Task worktrees for ${project.name}`}
      size="sm"
      onClose={onClose}
      dismissBlocked={pending ? "Git is creating the worktree" : undefined}
      footer={
        <>
          <Button disabled={pending} onClick={onClose}>
            Close
          </Button>
          <Button
            variant="primary"
            type="submit"
            form="create-task-worktree"
            disabled={!readyToCreate || !name}
            {...(setupReason && { reason: setupReason })}
            busy={pending}
          >
            Create worktree
          </Button>
        </>
      }
    >
      {projects.length > 1 ? (
        <Field label="Host and project">
          {(control) => (
            <select
              {...control}
              value={project.id}
              disabled={pending}
              onChange={(event) => {
                const next = projects.find((p) => p.id === event.currentTarget.value);
                if (next) chooseProject(next);
              }}
            >
              {projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.host === null
                    ? "This computer"
                    : (hosts.find((h) => h.id === p.host)?.label ?? p.host)}
                  : {p.name} ({p.path})
                </option>
              ))}
            </select>
          )}
        </Field>
      ) : (
        project.host !== null && (
          <p>
            Host <strong>{hostLabel}</strong>, folder <code>{project.path}</code>
          </p>
        )
      )}
      {setupError && <p role="alert">{setupError}</p>}
      {!entries && !error && !setupError && <output>Reading worktrees...</output>}
      {entries && entries.filter((entry) => entry.identity).length >= 2 && (
        <Button disabled={pending} onClick={() => setComparing(true)}>
          Compare worktrees
        </Button>
      )}
      {recoveryPath && (
        <output>
          Detached recovery worktree at <code className="break-all">{recoveryPath}</code>.
        </output>
      )}
      {entries && entries.length > 0 && (
        <ul>
          {entries.map((entry) => (
            <li key={entry.path}>
              <strong>{entry.branch}</strong> <span className="break-all">{entry.path}</span>
              {entry.identity && (
                <Button
                  size="sm"
                  aria-label={`Choose agent for ${entry.branch}`}
                  disabled={pending}
                  onClick={(event) => {
                    shell.tabs.openTaskAgentPicker(event.currentTarget, project, entry);
                    onClose();
                  }}
                >
                  Choose agent
                </Button>
              )}
              {project.host === null && (
                <Button
                  size="sm"
                  aria-label={`Remove ${entry.branch}`}
                  disabled={pending}
                  onClick={() => {
                    setError(undefined);
                    setInspectPath(undefined);
                    setRemoving(entry);
                  }}
                >
                  Remove
                </Button>
              )}
            </li>
          ))}
        </ul>
      )}
      <form
        id="create-task-worktree"
        onSubmit={(event) => {
          event.preventDefault();
          void reviewCreate();
        }}
      >
        <Field label="Task name">
          {(control) => (
            <TextInput
              {...control}
              data-autofocus
              disabled={pending}
              value={input}
              maxLength={64}
              placeholder="release-notes"
              onChange={(event) => setInput(event.target.value)}
            />
          )}
        </Field>
        {name && (
          <p>
            Branch <code>task/{name}</code> in{" "}
            <code className="break-all">
              {project.path}-task-{name}
            </code>
          </p>
        )}
        {alert}
      </form>
    </Dialog>
  );
}

export function TaskWorktreeDetails({
  shell,
  project,
  task,
  onClose,
}: {
  shell: Workbench;
  project: ProjectView;
  task: TaskWorktreeView;
  onClose: () => void;
}) {
  const [status, setStatus] = useState<GitStatusView>();
  const [error, setError] = useState<string>();
  const [file, setFile] = useState<GitStatusEntryView>();
  const hostLabel =
    project.host === null
      ? undefined
      : (shell.hosts.getSnapshot().view.hosts.find((host) => host.id === project.host)?.label ??
        project.host);
  const selection = useMemo(
    () =>
      task.identity
        ? {
            projectId: project.id,
            projectPath: project.path,
            branch: task.branch,
            path: task.path,
            identity: task.identity,
          }
        : undefined,
    [project.id, project.path, task],
  );

  useEffect(() => {
    let current = true;
    if (selection)
      void shell.projects.taskStatus(selection).then(
        (result) => {
          if (current) setStatus(result);
        },
        (failure: unknown) => {
          if (current) setError(messageOf(failure));
        },
      );
    return () => {
      current = false;
    };
  }, [shell.projects, selection]);

  return (
    <Dialog
      size="lg"
      title={task.branch}
      onClose={onClose}
      footer={<Button onClick={onClose}>Close</Button>}
    >
      <dl>
        <dt>Folder</dt>
        <dd className="break-all">{task.path}</dd>
      </dl>
      {selection && project.host === null && (
        <TaskServicePort check={(port) => shell.projects.taskPortInUse(selection, port)} />
      )}
      {!selection || error ? (
        <p role="alert">
          {error ?? "This checkout is unavailable. Reopen Task worktrees to refresh the list."}
        </p>
      ) : !status ? (
        <output>Reading changes…</output>
      ) : (
        <>
          {status.branch.oid && !status.stale && (
            <PullRequestDraft
              key={status.branch.oid}
              compare={(base) => shell.projects.taskPullRequestText(selection, base)}
            />
          )}
          <h3>Changes</h3>
          {!status.stale && status.branch.oid && (
            <TaskBranchActions
              key={JSON.stringify([project.host, selection, status.branch.oid])}
              hostLabel={hostLabel}
              run={(branch, approved) =>
                shell.projects.taskBranchAction(selection, branch, approved)
              }
            />
          )}
          {status.entries.some((row) => row.staged) && (
            <TaskCommitDraft
              key={JSON.stringify([selection, status.branch.oid])}
              read={() => shell.projects.taskStatus(selection)}
            />
          )}
          {status.truncated && <output>Git returned a partial list of changes.</output>}
          {!status.truncated && !status.entries.length && <p>No changes in this checkout.</p>}
          <ul className="max-h-56 overflow-auto">
            {status.entries.map((entry) => (
              <li key={JSON.stringify([entry.path, entry.staged, entry.origPath])}>
                <button
                  type="button"
                  className="tm-button break-all"
                  disabled={!entry.exactPath}
                  aria-pressed={file === entry}
                  onClick={() => setFile(entry)}
                >
                  {entry.path} ({entry.staged ? "Staged" : "Working tree"}, {entry.state})
                </button>
                {!entry.exactPath && <span> File name cannot be displayed exactly.</span>}
              </li>
            ))}
          </ul>
          {file?.state === "conflicted" && !status.stale && (
            <TaskConflictResolution
              key={JSON.stringify([project.host, selection, file.path])}
              read={(approved) =>
                shell.projects.taskConflictResolution(selection, file.path, approved)
              }
              resolved={async () => {
                setStatus(await shell.projects.taskStatus(selection));
                setFile(undefined);
              }}
            />
          )}
          {file && (
            <TaskFileReview
              key={JSON.stringify([
                project.host,
                selection,
                file.path,
                file.staged,
                status.branch.oid,
              ])}
              hostId={project.host}
              shell={shell}
              selection={selection}
              head={status.stale ? null : status.branch.oid}
              path={file.path}
              scope={file.staged ? "staged" : "unstaged"}
            />
          )}
        </>
      )}
    </Dialog>
  );
}
