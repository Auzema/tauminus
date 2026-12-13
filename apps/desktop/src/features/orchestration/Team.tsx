// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useEffect, useRef } from "react";
import type { OrchestraTarget } from "@/ipc/orchestra.ts";
import type { ProjectView } from "@/ipc/index.ts";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { AgentMark, ArrowDown, ArrowUp, GitBranch, Plus, Trash, Warning } from "@/design/icons.tsx";
import { Button, Checkbox, Field, IconButton, Select, TextInput } from "@/design/index.ts";
import { Textarea } from "@/design/Field.tsx";
import { HostSelect, type CatalogState } from "./Catalog.tsx";
import { CliDetails } from "./CliDetails.tsx";
import {
  agentName,
  agentOf,
  assign,
  choice,
  maxTask,
  maxFallbacks,
  maxWorkers,
  modelIssue,
  projectOptions,
  roleName,
  unavailable,
  type Destination,
} from "./plan.ts";

export function TeamTree({
  targets,
  hosts,
  index,
  select,
  extra,
}: {
  targets: OrchestraTarget[];
  hosts: Destination[];
  index: number;
  select: (index: number) => void;
  extra: ReactNode[];
}) {
  const tree = useRef<HTMLOListElement>(null);
  useEffect(() => {
    const current = tree.current?.querySelector<HTMLElement>("[aria-current]");
    if (current && index >= 0) current.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [index]);
  return (
    <ol ref={tree} className="orchestra-tree" aria-label="Parent and workers">
      {targets.map((target, i) => {
        const name = agentName(target) || "Select CLI";
        const host = hosts.find((h) => h.id === target.hostId);
        return (
          <li key={roleName(i)}>
            <button
              type="button"
              aria-current={i === index ? "true" : undefined}
              onClick={() => select(i)}
            >
              <AgentIcon agent={name} fallback={<AgentMark />} size={18} />
              <span className="flex min-w-0 flex-col">
                <span className="text-[length:var(--tm-fs-xs)] text-muted">{roleName(i)}</span>
                <strong>{name}</strong>
                <span className="truncate text-muted">{host?.name ?? "Missing host"}</span>
              </span>
              {extra[i]}
            </button>
          </li>
        );
      })}
    </ol>
  );
}

type TeamProps = {
  targets: OrchestraTarget[];
  index: number;
  hosts: Destination[];
  projects: readonly ProjectView[];
  state: CatalogState;
  problems: (string | undefined)[];
  prompt: string;
  setPrompt: (prompt: string) => void;
  select: (index: number) => void;
  replace: (target: OrchestraTarget) => void;
  add: () => void;
  remove: () => void;
  openSettings: () => void;
};

export function Team(props: TeamProps) {
  const { targets, index, hosts, projects, state, problems, select, replace } = props;
  const target = targets[index]!;
  const { hostId, cli, model } = target;
  const host = hosts.find((h) => h.id === hostId);
  const folders = projectOptions(projects, hostId);
  const folder = folders.find((p) => p.id === target.projectId);
  const selected = agentOf(target, state.agents);
  const profileName =
    cli === "codex" ? "Codex profile" : cli === "opencode" ? "OpenCode agent" : "";
  const hasModel = cli !== "custom" && !!cli;
  const why = problems[index];
  const accessBlocked = index > 0 && !targets[0]?.fullAccess;
  const installed = selected?.status === "found";
  return (
    <div className="orchestra-layout">
      <aside className="orchestra-sidebar tm-scroll-page">
        <TeamTree
          targets={targets}
          hosts={hosts}
          index={index}
          select={select}
          extra={problems.map((problem, i) =>
            problem ? (
              <span key={roleName(i)} className="text-warn" data-tip={problem}>
                <Warning />
                <span className="tm-sr">{problem}</span>
              </span>
            ) : null,
          )}
        />
        <Button
          icon={<Plus />}
          disabled={targets.length > maxWorkers}
          reason="A team can have up to six workers."
          onClick={props.add}
        >
          Add worker
        </Button>
        <p className="orchestra-hint">
          The parent plans the work, then reviews the results from each worker.
        </p>
      </aside>
      <section
        key={index}
        className="orchestra-page tm-scroll-page"
        aria-label={roleName(index) + " setup"}
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h3>{roleName(index)}</h3>
          {index > 0 && (
            <Button
              size="sm"
              variant="ghost"
              icon={<Trash />}
              onClick={props.remove}
              disabled={targets.length === 2}
              reason="Keep at least one worker."
            >
              Remove worker
            </Button>
          )}
        </div>
        {index === 0 ? (
          <Field label="Team task">
            {(p) => (
              <Textarea
                {...p}
                data-autofocus
                rows={3}
                value={props.prompt}
                maxLength={maxTask}
                onChange={(e) => props.setPrompt(e.currentTarget.value)}
                placeholder="Describe what the team should deliver and how to verify it."
              />
            )}
          </Field>
        ) : (
          <Field label="Worker task" hint="Leave blank for the parent to assign the task.">
            {(p) => (
              <Textarea
                {...p}
                rows={2}
                value={target.task ?? ""}
                maxLength={maxTask}
                onChange={(e) => replace({ ...target, task: e.currentTarget.value })}
                placeholder="Give this worker a specific part of the task."
              />
            )}
          </Field>
        )}
        <div className="orchestra-pair">
          <HostSelect
            hosts={hosts}
            host={hostId}
            change={(next) => {
              const empty = assign({ ...target, hostId: next, projectId: "" });
              replace({ ...empty, cli: cli === "custom" ? "" : cli });
            }}
          />
          <Field label="Project">
            {(p) => (
              <Select
                {...p}
                describeValue
                options={folders.map((f) => ({
                  label: f.name,
                  value: f.id,
                  searchLabel: f.name + " " + f.path,
                }))}
                placeholder={folders.length ? "Choose project" : "No saved projects"}
                value={target.projectId}
                disabled={!folders.length}
                reason="Add a project in the Hosts sidebar."
                onChange={(projectId) => replace({ ...target, projectId })}
              />
            )}
          </Field>
        </div>
        {folder ? (
          <p className="orchestra-path">{folder.path}</p>
        ) : (
          <p className="orchestra-hint">
            {folders.length
              ? "Choose the checkout on this host."
              : "In Hosts, use Add project to save a folder on this host."}
          </p>
        )}
        {host?.prod && (
          <p className="orchestra-note">
            This is a production host. Review the task and permissions before starting.
          </p>
        )}
        <div className="orchestra-pair items-end">
          <Field label="CLI">
            {(p) => (
              <Select
                {...p}
                describeValue
                value={selected?.command}
                placeholder="Select CLI"
                options={state.agents.map((agent) => {
                  const reason = unavailable(agent, choice(state.prefs, hostId, agent), index);
                  return {
                    value: agent.command,
                    label: agent.name,
                    ...(reason && { disabled: true, reason }),
                  };
                })}
                onChange={(command) =>
                  replace(
                    assign(
                      target,
                      state.agents.find((agent) => agent.command === command),
                    ),
                  )
                }
              />
            )}
          </Field>
          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              onClick={() => void state.rescan()}
              disabled={!state.canScan || !host?.connected}
              busy={!!state.scan?.busy}
              reason={state.canScan ? "Connect to this host first." : "Scans unavailable."}
            >
              Scan CLIs
            </Button>
            <Button size="sm" variant="ghost" onClick={props.openSettings}>
              Manage roles
            </Button>
          </div>
        </div>
        {state.scan?.error && (
          <p role="alert" className="orchestra-error">
            {state.scan.error}
          </p>
        )}
        {installed && (
          <p className="orchestra-path">
            {selected.path} {selected.version}
          </p>
        )}
        {selected?.cli === "custom" && (
          <div className="orchestra-note">
            <p>Review this executable in the native prompt before using it with project files.</p>
            <code>{target.executable}</code>
          </div>
        )}
        {hasModel && (
          <div className={profileName ? "orchestra-pair" : ""}>
            <Field label={cli === "opencode" ? "Provider/model" : "Model"}>
              {(p) => (
                <TextInput
                  {...p}
                  value={model}
                  onChange={(e) => replace({ ...target, model: e.currentTarget.value })}
                  placeholder={cli === "opencode" ? "provider/model" : "CLI default"}
                  autoComplete="off"
                  spellCheck={false}
                />
              )}
            </Field>
            {profileName && (
              <Field label={profileName}>
                {(p) => (
                  <TextInput
                    {...p}
                    value={target.profile ?? ""}
                    onChange={(e) => replace({ ...target, profile: e.currentTarget.value })}
                    placeholder="Configured name"
                    autoComplete="off"
                    spellCheck={false}
                  />
                )}
              </Field>
            )}
          </div>
        )}
        {selected && hasModel && (
          <CliDetails
            key={JSON.stringify([hostId, selected.command])}
            state={state}
            agent={selected}
            online={!!host?.connected}
            model={model}
            onModel={(next) => replace({ ...target, model: next })}
          />
        )}
        {index > 0 && cli === "opencode" && <Fallbacks target={target} replace={replace} />}
        {index > 0 && (
          <div className="space-y-1">
            <Checkbox
              label="Use a separate Git worktree"
              checked={!!target.worktree}
              onChange={(e) => replace({ ...target, worktree: e.currentTarget.checked })}
            />
            <p className="orchestra-hint flex gap-1">
              <GitBranch className="shrink-0" />
              {target.worktree
                ? "The worktree stays on disk for review."
                : "Workers in the same checkout can change each other’s files."}
            </p>
          </div>
        )}
        {hostId === null && hasModel && (
          <div className="space-y-1">
            <Checkbox
              label="Request full local access"
              disabled={accessBlocked}
              reason="The parent must request full local access first."
              checked={!!target.fullAccess}
              onChange={(e) => replace({ ...target, fullAccess: e.currentTarget.checked })}
            />
            <p className="orchestra-hint">
              {accessBlocked
                ? "The parent must request full local access first."
                : "First request Full access in CLIs & accounts. This CLI can then run commands and change files outside the project. The run still needs native confirmation."}
            </p>
          </div>
        )}
        {why && why !== "Choose a saved project." && <p className="orchestra-note">{why}</p>}
      </section>
    </div>
  );
}

function Fallbacks({
  target,
  replace,
}: {
  target: OrchestraTarget;
  replace: (next: OrchestraTarget) => void;
}) {
  const models = target.fallbackModels;
  const update = (fallbackModels: string[]) => replace({ ...target, fallbackModels });
  function move(index: number, step: number) {
    const next = [...models];
    const item = next.splice(index, 1)[0];
    if (item !== undefined) next.splice(index + step, 0, item);
    update(next);
  }
  return (
    <section className="space-y-2 border-y border-line py-3" aria-label="OpenCode fallback order">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <strong>Quota fallback order</strong>
        <Button
          size="sm"
          icon={<Plus />}
          disabled={models.length >= maxFallbacks}
          reason="Choose up to five alternate providers."
          onClick={() => update([...models, ""])}
        >
          Add fallback
        </Button>
      </div>
      <p className="orchestra-hint">
        The parent can choose a listed provider if credit runs out. Put preferred providers first.
        After a tool runs, a retry requires the same OpenCode session. Other errors stop the worker.
      </p>
      {models.map((model, i) => (
        <div key={"priority-" + (i + 1)} className="flex items-center gap-1">
          <span>{i + 1}.</span>
          <TextInput
            aria-label={"Fallback " + (i + 1)}
            value={model}
            placeholder="provider/model"
            autoComplete="off"
            spellCheck={false}
            onChange={(e) => update(models.with(i, e.currentTarget.value))}
          />
          <IconButton
            size="sm"
            label={"Move fallback " + (i + 1) + " up"}
            disabled={i === 0}
            onClick={() => move(i, -1)}
            icon={<ArrowUp />}
          />
          <IconButton
            size="sm"
            label={"Move fallback " + (i + 1) + " down"}
            disabled={i === models.length - 1}
            onClick={() => move(i, 1)}
            icon={<ArrowDown />}
          />
          <IconButton
            size="sm"
            label={"Remove fallback " + (i + 1)}
            onClick={() => update(models.filter((_, j) => j !== i))}
            icon={<Trash />}
          />
        </div>
      ))}
      {models.length > 0 && !modelIssue(target) && (
        <p className="orchestra-hint">Review and approve this order before starting the run.</p>
      )}
    </section>
  );
}
