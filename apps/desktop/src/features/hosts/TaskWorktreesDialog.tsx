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
  const [pending, setPending] = useState(false);
  const [error, setError] = useState<string>();
  const publish = (trees: TaskWorktreeView[]) => {
    if (revealInTree && shell.projects.publishTaskWorktrees(project, trees)) {
      shell.tree.setOpen(projectKey(project.id), true);
    }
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
    try {
      const added = await shell.projects.createWorktree(project.id, project.path, name);
      publish([...entries, added]);
      onClose();
    } catch (failure) {
      setError(messageOf(failure));
      setPending(false);
    }
  };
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
      {entries && entries.length > 0 && (
        <ul>
          {entries.map((entry) => (
            <li key={entry.path}>
              <strong>{entry.branch}</strong> <span className="break-all">{entry.path}</span>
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
        {error && <p role="alert">{error}</p>}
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
