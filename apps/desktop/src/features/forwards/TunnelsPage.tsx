// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useDialogBack, type DialogBackRef } from "@/design/dialog-back.ts";
import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import type { HostView, ForwardSpec, ForwardState, ProjectView } from "@/ipc/index.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { sshConnectionText } from "@/features/hosts/host-axes.ts";
import type { LinkView } from "@/ipc/index.ts";
import { PromptDialog } from "@/features/ssh/PromptDialog.tsx";
import { visibleText } from "@/features/terminal/visible-text.ts";
import { ruleKey, type ForwardsStore } from "./forwards-store.ts";
import { opensToNetwork } from "./rules.ts";
import { pendingChanges, previewTabIds, tunnelRoute, tunnelUrl, validPort } from "./tunnels.ts";
import { TunnelForm } from "./TunnelForm.tsx";
import "./tunnels.css";

type Saved = ForwardSpec & { id: string };
const identified = (rule: ForwardSpec): rule is Saved => typeof rule.id === "string";

function serviceHint(state?: ForwardState): string | undefined {
  if (state?.port == null) {
    const detail = state?.failure?.message ?? state?.ended;
    return detail ? visibleText(detail) : (detail ?? undefined);
  }
  switch (state.service.state) {
    case "notResponding":
      return "No reply from the service";
    case "answering":
      return "Service answering";
    case "notChecked":
      return "Service not checked";
    case "notApplicable":
      return undefined;
  }
  return undefined;
}

function TunnelCard({
  shell,
  store,
  host,
  rule,
  state,
  edit,
  owner,
  project,
  previews,
}: {
  shell: Workbench;
  store: ForwardsStore;
  host: HostView;
  rule: Saved;
  state: ForwardState | undefined;
  edit: () => void;
  owner: string;
  project: ProjectView | undefined;
  previews: readonly string[];
}) {
  const [chosen, setChosen] = useState("");
  const [confirmDelete, setConfirmDelete] = useState(false);
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const menu = useRef<HTMLDetailsElement>(null);
  const starting = store.isStarting(host.id, rule.id);
  const pending = busy || starting || state?.applying === true;
  const active = state?.port != null;
  const error = store.getSnapshot().errors.get(ruleKey(host.id, rule.id));
  const conflict = state?.failure?.kind === "portInUse" ? state.failure : undefined;
  const status = active
    ? "Running"
    : starting
      ? "Starting"
      : conflict
        ? "Port in use"
        : state?.failure || error || state?.ended
          ? "Error"
          : "Stopped";
  const shape = state?.running ?? rule;
  const url = tunnelUrl(rule, state);
  const telnet = host.protocol === "telnet";
  const label = visibleText(rule.label);
  const hint = serviceHint(state);
  const run = async (action: () => Promise<void>) => {
    if (busy) return;
    if (menu.current) menu.current.open = false;
    setBusy(true);
    setMessage("");
    try {
      await action();
    } catch (failure) {
      setMessage(messageOf(failure));
    } finally {
      setBusy(false);
    }
  };
  const changePort = async (port: number) => {
    await shell.hosts.editForward(host.id, { kind: "port", id: rule.id, port });
    if (active) await store.apply(host.id, rule.id);
    else await store.start(host.id, rule.id);
  };
  const stop = async () => {
    await store.stop(host.id, rule.id);
    if (!store.isRunning(host.id, rule.id)) {
      setMessage(
        previews.length
          ? "Stopped. " +
              previews.length +
              (previews.length === 1 ? " preview tab" : " preview tabs") +
              " lost the service."
          : "Stopped. No preview tabs lost the service.",
      );
    }
  };
  return (
    <li className="tm-tunnel-card" aria-label={label}>
      <div className="tm-tunnel-info">
        <div className="tm-tunnel-title">
          <strong>{label}</strong>
          <span className="tm-tunnel-pill" data-state={status}>
            {status}
          </span>
          {(active ? state?.exposed : opensToNetwork(rule.bind)) && (
            <span>Open to the network</span>
          )}
        </div>
        <code>{visibleText(tunnelRoute(rule, host.label, state))}</code>
        <small>{owner}</small>
        <small>
          {project?.host === host.id
            ? "Project · " + visibleText(project.name)
            : rule.project
              ? "Project unavailable"
              : "No project"}
        </small>
        {shape.kind === "local" && (
          <small>
            {previews.length} {previews.length === 1 ? "tab" : "tabs"}
          </small>
        )}
        {hint && <small>{hint}</small>}
        {active && pendingChanges(rule, state) && (
          <p>
            Saved changes are waiting for Apply.{" "}
            <button
              className="tm-btn"
              disabled={pending || telnet}
              onClick={() => void run(() => store.apply(host.id, rule.id))}
            >
              Apply
            </button>
          </p>
        )}
        {error && error !== state?.failure?.message && <p role="alert">{visibleText(error)}</p>}
        {conflict && (
          <div className="tm-tunnel-fix">
            <span>
              {conflict.owner
                ? "Port held by " + visibleText(conflict.owner)
                : "Port owner unknown"}
            </span>
            {conflict.suggestion !== null && (
              <button
                className="tm-btn"
                disabled={pending || telnet}
                onClick={() => void run(() => changePort(conflict.suggestion!))}
              >
                Use {conflict.suggestion}
              </button>
            )}
            <input
              className="tm-input"
              value={chosen}
              inputMode="numeric"
              placeholder="Port"
              aria-label={"Port for " + label}
              onChange={(e) => setChosen(e.target.value)}
            />
            <button
              className="tm-btn"
              disabled={pending || telnet || !validPort(chosen)}
              onClick={() => void run(() => changePort(Number(chosen)))}
            >
              Start
            </button>
          </div>
        )}
        {message && <output>{visibleText(message)}</output>}
      </div>
      <div className="tm-tunnel-actions">
        {shape.kind === "local" && (
          <button
            className="tm-btn"
            disabled={!previews.length && project?.host !== host.id}
            title={
              !previews.length && project?.host !== host.id
                ? "Choose a project for this tunnel"
                : undefined
            }
            onClick={() => {
              const tab = previews[0];
              if (project?.host === host.id) shell.tabs.openPreview(project, rule.id);
              else if (tab) shell.tabs.showTab(tab);
              shell.hostActions.closeHostTools();
            }}
          >
            Open preview
          </button>
        )}
        {shape.kind !== "dynamic" && (
          <button
            className="tm-btn"
            disabled={!url}
            title={
              shape.kind === "remote" && !url
                ? "This listener is on the SSH host. Its address may only be reachable there."
                : undefined
            }
            onClick={() => {
              if (url) shell.terminalTools.copyText(url);
            }}
          >
            Copy URL
          </button>
        )}
        {active || state?.starting ? (
          <button className="tm-btn" disabled={busy} onClick={() => void run(stop)}>
            Stop
          </button>
        ) : (
          !conflict && (
            <button
              className="tm-btn"
              disabled={pending || telnet}
              onClick={() => void run(() => store.start(host.id, rule.id))}
            >
              Start
            </button>
          )
        )}
        <details ref={menu} className="tm-tunnel-menu" name="tunnel-actions">
          <summary className="tm-btn" aria-label={"More actions for " + label}>
            More
          </summary>
          <div>
            <button disabled={pending} onClick={edit}>
              Edit
            </button>
            <button
              disabled={pending || telnet}
              onClick={() =>
                void run(async () => {
                  await store.duplicate(host.id, rule.id);
                  await shell.hosts.load();
                })
              }
            >
              Duplicate
            </button>
            <button
              disabled={!active || pending || telnet}
              onClick={() => void run(() => store.apply(host.id, rule.id))}
            >
              Restart
            </button>
            {active && shape.kind === "local" && (
              <button
                disabled={pending}
                onClick={() => void run(() => store.check(host.id, rule.id))}
              >
                Check service
              </button>
            )}
            <button
              disabled={active || pending}
              title={active ? "Stop the tunnel before deleting it" : undefined}
              onClick={() => {
                if (menu.current) menu.current.open = false;
                setConfirmDelete(true);
              }}
            >
              Delete
            </button>
          </div>
        </details>
      </div>
      {confirmDelete && (
        <div>
          Delete {label}?{" "}
          <button className="tm-btn" onClick={() => setConfirmDelete(false)}>
            Cancel
          </button>
          <button
            className="tm-btn"
            disabled={pending || active}
            onClick={() =>
              void run(() => shell.hosts.editForward(host.id, { kind: "delete", id: rule.id }))
            }
          >
            Confirm delete
          </button>
        </div>
      )}
    </li>
  );
}

export function TunnelsPage({
  backRef,
  initialProject,
  shell,
  store,
  host,
  hosts,
  projects,
  allHosts,
  onEditing,
  onSaving,
  links,
  nowMs,
  onDirty,
  leave,
}: {
  shell: Workbench;
  store: ForwardsStore;
  backRef?: DialogBackRef;
  initialProject?: string | undefined;
  host: HostView | undefined;
  hosts: readonly HostView[];
  projects: readonly ProjectView[];
  allHosts: boolean;
  onEditing: (open: boolean) => void;
  onSaving: (saving: boolean) => void;
  links: ReadonlyMap<string, LinkView>;
  nowMs: number;
  onDirty: (dirty: boolean) => void;
  leave: (done: () => void) => void;
}) {
  const state = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const { tabs } = useSyncExternalStore(shell.workspace.subscribe, shell.workspace.getSnapshot);
  useEffect(() => store.watch(), [store]);
  const [editor, setEditor] = useState<
    { host: string; rule?: Saved; project?: string } | undefined
  >(() =>
    host && initialProject && projects.some((p) => p.id === initialProject && p.host === host.id)
      ? { host: host.id, project: initialProject }
      : undefined,
  );
  const selected = allHosts ? hosts : host ? [host] : [];
  const owner = editor && hosts.find((item) => item.id === editor.host);
  const forwardingHosts = new Set(
    [...state.running.values()].filter((rule) => rule.transportConnected).map((rule) => rule.host),
  );
  const ownerText = (item: HostView) =>
    item.protocol === "telnet"
      ? visibleText(item.label) + " · SSH tunnels unavailable for Telnet hosts"
      : "SSH host " +
        visibleText(item.label) +
        " · " +
        (forwardingHosts.has(item.id)
          ? "Connected"
          : visibleText(sshConnectionText(links.get(item.id), nowMs)));
  const editing = !!owner;
  useEffect(() => {
    onEditing(editing);
    return () => {
      onEditing(false);
      onDirty(false);
    };
  }, [editing, onEditing, onDirty]);
  useDialogBack(backRef, editing ? () => leave(() => setEditor(undefined)) : undefined);
  const cards = selected.flatMap((item) =>
    item.forwards.filter(identified).map((rule) => ({ host: item, rule })),
  );
  const projectsById = new Map(projects.map((item) => [item.id, item]));
  const reason = !host || host.protocol === "telnet" ? "Pick an SSH host as target" : undefined;
  const prompt = state.prompt && (
    <PromptDialog prompt={state.prompt.prompt} onAnswer={state.prompt.answer} />
  );
  if (editor && owner) {
    const original = editor.rule;
    return (
      <>
        <TunnelForm
          key={original?.id ?? "new"}
          rule={original}
          initialProject={editor.project}
          projects={projects.filter((item) => item.host === owner.id)}
          owner={ownerText(owner)}
          cancel={() => leave(() => setEditor(undefined))}
          onDirty={() => onDirty(true)}
          save={async (draft) => {
            onSaving(true);
            try {
              await shell.hosts.editForward(owner.id, { kind: "save", rule: draft });
              setEditor((current) => (current === editor ? undefined : current));
            } finally {
              onSaving(false);
            }
          }}
        />
        {prompt}
      </>
    );
  }
  return (
    <>
      <div className="tm-tunnels-head">
        <h3>
          {host ? "Tunnels on " + visibleText(host.label) : "Tunnels"} <span>{cards.length}</span>
        </h3>
        <button
          className="tm-btn tm-btn-primary"
          disabled={!!reason}
          title={reason}
          onClick={() => {
            if (host) setEditor({ host: host.id });
          }}
        >
          New
        </button>
      </div>
      {reason && <p className="text-muted">{reason}</p>}
      {cards.length === 0 && <p>No saved tunnels.</p>}
      <ul className="tm-tunnel-list">
        {cards.map(({ host: item, rule }) => (
          <TunnelCard
            key={ruleKey(item.id, rule.id)}
            shell={shell}
            host={item}
            owner={ownerText(item)}
            project={rule.project ? projectsById.get(rule.project) : undefined}
            previews={previewTabIds(tabs, item.id, rule)}
            rule={rule}
            state={state.running.get(ruleKey(item.id, rule.id))}
            store={store}
            edit={() => setEditor({ host: item.id, rule })}
          />
        ))}
      </ul>
      {prompt}
    </>
  );
}
