// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useEffectEvent, useState } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Field, TextInput } from "@/design/Field.tsx";
import type { ProjectView, TaskWorktreeView } from "@/ipc/projects.ts";
import { messageOf } from "./hosts-store.ts";
import { projectKey } from "./tree-state.ts";

export function TaskWorktreesDialog({
  shell,
  project,
  onClose,
  revealInTree = false,
}: {
  shell: Workbench;
  project: ProjectView;
  onClose: () => void;
  revealInTree?: boolean;
}) {
  const [entries, setEntries] = useState<TaskWorktreeView[]>();
  const [name, setName] = useState("");
  const [removing, setRemoving] = useState<TaskWorktreeView>();
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string>();
  const [inspectPath, setInspectPath] = useState<string>();
  const [recoveryPath, setRecoveryPath] = useState<string>();
  const publish = (trees: TaskWorktreeView[]) => {
    const current = shell.projects.publishTaskWorktrees(project, trees);
    if (current && revealInTree) {
      shell.tree.setOpen(projectKey(project.id), true);
    }
    return current;
  };
  const received = useEffectEvent((trees: TaskWorktreeView[]) => {
    setEntries(trees);
    publish(trees);
  });
  useEffect(() => {
    let active = true;
    void shell.projects.taskWorktrees(project.id).then(
      (trees) => {
        if (active) received(trees);
      },
      (failure: unknown) => {
        if (active) setError(messageOf(failure));
      },
    );
    return () => {
      active = false;
    };
  }, [shell, project.id]);
  const valid = /^[a-z0-9][a-z0-9_-]{0,63}$/i.test(name);
  const create = async () => {
    if (!entries || !valid || pending) return;
    setPending(true);
    setError(undefined);
    setInspectPath(undefined);
    try {
      const added = await shell.projects.createWorktree(project.id, project.path, name);
      publish([...entries, added]);
      onClose();
    } catch (failure) {
      setError(messageOf(failure));
      setPending(false);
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

    const remaining = kept === undefined ? entries : entries.filter((entry) => entry !== removing);
    try {
      const registered = await shell.projects.taskWorktrees(project.id);
      if (publish(registered)) {
        setEntries(registered);
        if (
          !registered.some(
            (entry) => entry.path === removing.path && entry.branch === removing.branch,
          )
        ) {
          setRemoving(undefined);
        }
      } else {
        setEntries(remaining);
      }
    } catch (failure) {
      if (kept !== undefined) {
        setEntries(remaining);
        publish(remaining);
        setError(
          `Worktree removed. Reopen Task worktrees to refresh the list. ${messageOf(failure)}`,
        );
      }
    } finally {
      if (kept !== undefined) setRemoving(undefined);
      setPending(false);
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
            disabled={!entries || !valid || pending}
            busy={pending}
          >
            Create worktree
          </Button>
        </>
      }
    >
      {!entries && !error && <output>Reading worktrees...</output>}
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
            </li>
          ))}
        </ul>
      )}
      <form
        id="create-task-worktree"
        onSubmit={(event) => {
          event.preventDefault();
          void create();
        }}
      >
        <Field label="Task name">
          {(control) => (
            <TextInput
              {...control}
              data-autofocus
              value={name}
              maxLength={64}
              placeholder="release-notes"
              onChange={(event) => setName(event.target.value)}
            />
          )}
        </Field>
        {valid && (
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
  task,
  onClose,
}: {
  task: TaskWorktreeView;
  onClose: () => void;
}) {
  return (
    <Dialog
      size="sm"
      title={task.branch}
      onClose={onClose}
      footer={<Button onClick={onClose}>Close</Button>}
    >
      <dl>
        <dt>Folder</dt>
        <dd className="break-all">{task.path}</dd>
      </dl>
    </Dialog>
  );
}
