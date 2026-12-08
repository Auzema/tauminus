// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Field, TextInput } from "@/design/Field.tsx";
import { Select } from "@/design/Select.tsx";
import { visibleText } from "@/features/terminal/visible-text.ts";
import type { ProjectView, SessionInventoryView } from "@/ipc/index.ts";

import { messageOf } from "./hosts-store.ts";
import type { InventoryStore } from "./inventory-store.ts";
import { familyOfText, projectNameFrom } from "./project-dialog.ts";

import { reportedPathKey } from "./project-pick.ts";

type Listed = SessionInventoryView["sessions"][number];
interface SessionProps {
  inventory: InventoryStore;
  host: string;
  session: Listed | undefined;
  name: string;
  projects: readonly ProjectView[];
  onClose: () => void;
}

export function AssignSessionDialog({
  shell,
  inventory,
  host,
  session,
  name,
  projects,
  onClose,
}: SessionProps & { shell: Workbench }) {
  const [choice, setChoice] = useState("");
  const [typed, setTyped] = useState<string>();
  const [error, setError] = useState<string>();
  const [busy, setBusy] = useState(false);
  const sameHost = projects.filter((project) => project.host === host);
  const existing = sameHost.find((p) => p.id === choice);
  const paths = [
    ...new Set(
      session?.windows.flatMap((w) => [w.startDir, w.currentDir]).filter((p): p is string => !!p),
    ),
  ];
  const used = new Set(sameHost.map((p) => reportedPathKey(p.path)));
  const available = paths.filter((p) => !used.has(reportedPathKey(p)));
  // Project IDs cannot contain a slash. Keep the path itself as the choice:
  // a refreshed inventory can never silently substitute another directory.
  const path = available.find((p) => "path/" + p === choice);
  const projectName = typed ?? (path ? projectNameFrom(path, familyOfText(path)) : "");
  const options = [
    ...sameHost.map((p) => ({ value: p.id, label: p.name + " (" + visibleText(p.path) + ")" })),
    ...available.map((p) => ({
      value: "path/" + p,
      label: "Create project from " + visibleText(p),
    })),
  ];
  const disabledReason = !session
    ? "The session is no longer listed"
    : !existing && !path
      ? "Choose a project or a listed folder"
      : path && !projectName.trim()
        ? "Enter a name"
        : undefined;
  const save = async () => {
    if (busy || !session || disabledReason) return;
    setBusy(true);
    setError(undefined);
    let created: ProjectView | undefined;
    try {
      if (path) {
        created = (
          await shell.projects.add({
            host,
            path,
            name: projectName.trim(),
            origin: "assignSession",
          })
        ).added;
        // Project and mapping use different stores. If the mapping fails,
        // retry against the project already created.
        setChoice(created.id);
      }
      const project = created ?? existing;
      if (project) {
        await inventory.setMapping(
          host,
          { instance: session.instance, runtimeId: session.id },
          project.id,
        );
        onClose();
      }
    } catch (cause) {
      setError((created ? "Project created. " : "") + messageOf(cause));
    } finally {
      setBusy(false);
    }
  };
  return (
    <Dialog
      size="md"
      title="Assign session"
      description={name}
      dirty={!busy && !!choice}
      onClose={() => {
        if (!busy) onClose();
      }}
      footer={
        <>
          <Button disabled={busy} onClick={onClose}>
            Cancel
          </Button>
          <Button
            variant="primary"
            type="submit"
            form="assign-session"
            disabled={disabledReason !== undefined}
            {...(disabledReason && { reason: disabledReason })}
            busy={busy}
          >
            Assign
          </Button>
        </>
      }
    >
      <form
        id="assign-session"
        className="grid gap-3"
        onSubmit={(event) => {
          event.preventDefault();
          void save();
        }}
      >
        {session ? (
          <table className="w-full table-fixed text-left text-xs">
            <thead className="text-muted">
              <tr>
                <th>Window</th>
                <th>Start directory</th>
                <th>Current directory</th>
              </tr>
            </thead>
            <tbody>
              {session.windows.map((w) => (
                <tr key={w.index} className="align-top">
                  <th scope="row" className="break-words py-1 pr-2 font-normal">
                    {w.index} · {visibleText(w.name)}
                  </th>
                  <td className="break-all py-1 pr-2 font-mono">
                    {w.startDir ? visibleText(w.startDir) : "unknown"}
                  </td>
                  <td className="break-all py-1 pr-2 font-mono">
                    {w.currentDir ? visibleText(w.currentDir) : "unknown"}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        ) : (
          <output>The session is no longer listed.</output>
        )}
        <Field label="Project">
          {(control) => (
            <Select
              {...control}
              value={choice}
              options={options}
              placeholder="Choose a project"
              disabled={busy || !session}
              onChange={(value) => {
                setChoice(value);
                setTyped(undefined);
                setError(undefined);
              }}
            />
          )}
        </Field>
        {path && (
          <Field label="Name">
            {(control) => (
              <TextInput
                {...control}
                placeholder="Folder name"
                value={projectName}
                disabled={busy}
                onChange={(event) => setTyped(event.target.value)}
              />
            )}
          </Field>
        )}
        {error && (
          <p role="alert" className="tm-field-error">
            {error}
          </p>
        )}
      </form>
    </Dialog>
  );
}

export function RemoveSessionMapping({
  inventory,
  host,
  session,
}: Pick<SessionProps, "inventory" | "host" | "session">) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  if (!session || session.placement.kind !== "project" || !session.placement.confirmed) return null;
  const remove = async () => {
    setBusy(true);
    setError(undefined);
    try {
      await inventory.setMapping(host, { instance: session.instance, runtimeId: session.id }, null);
    } catch (cause) {
      setError(messageOf(cause));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="mt-3">
      <Button busy={busy} onClick={() => void remove()}>
        Remove mapping
      </Button>
      {error && (
        <p role="alert" className="tm-field-error">
          {error}
        </p>
      )}
    </div>
  );
}

export function DiscoveredSessionInfo({
  inventory,
  host,
  session,
  name,
  projects,
  onClose,
}: SessionProps) {
  const placement = session?.placement;
  const project =
    placement?.kind === "project" &&
    projects.find((p) => p.host === host && p.id === placement.projectId);
  return (
    <Dialog
      size="sm"
      title="Session info"
      description={name}
      onClose={onClose}
      footer={
        <Button variant="primary" onClick={onClose}>
          Done
        </Button>
      }
    >
      {session ? (
        <>
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 text-[13px]">
            <dt className="text-muted">Runtime</dt>
            <dd>{session.runtime}</dd>
            <dt className="text-muted">Instance</dt>
            <dd className="break-all">{visibleText(session.instance)}</dd>
            <dt className="text-muted">Session ID</dt>
            <dd>{visibleText(session.id)}</dd>
            <dt className="text-muted">Project</dt>
            <dd>{project ? project.name : "Unassigned"}</dd>
            {project && (
              <>
                <dt className="text-muted">Origin</dt>
                <dd>
                  {project.origin.kind === "assignSession"
                    ? "Created from Assign session"
                    : project.origin.kind === "herdr"
                      ? "Discovered via Herdr"
                      : "Added manually"}
                </dd>
              </>
            )}
          </dl>
          <RemoveSessionMapping inventory={inventory} host={host} session={session} />
        </>
      ) : (
        <p>The session is no longer listed.</p>
      )}
    </Dialog>
  );
}
