// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/Button.tsx";
import { Plus, Refresh, WebPage } from "@/design/icons.tsx";
import { ruleKey } from "@/features/forwards/forwards-store.ts";
import { missingRemoteScope } from "@/features/forwards/rules.ts";
import { endpoint } from "@/features/forwards/tunnels.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { PromptDialog } from "@/features/ssh/PromptDialog.tsx";
import { visibleText } from "@/features/terminal/visible-text.ts";
import type { ProjectTree } from "./inspector-store.ts";
import type { ForwardSpec } from "@/ipc/index.ts";
import type { ListeningService } from "@/ipc/inspector.ts";

function destination(ip: string) {
  if (ip === "*" || ip === "0.0.0.0") return "127.0.0.1";
  return ip === "::" ? "::1" : ip;
}

type ScanOutcome =
  | { status: "pending" }
  | { status: "ready"; listeners: ListeningService[] }
  | { status: "failed"; message: string };

/** Keep the request across verification, but retire it when the verified tree or project changes. */
export function usePortScan(projectScope: string, tree: ProjectTree | undefined) {
  const [request, setRequest] = useState<
    { projectScope: string; tree: ProjectTree; outcome: ScanOutcome } | undefined
  >();
  if (request && (request.projectScope !== projectScope || (tree && request.tree !== tree)))
    setRequest(undefined);
  const outcome = request?.tree === tree ? request?.outcome : undefined;
  const start = async () => {
    if (!tree?.client.scanPorts || outcome?.status === "pending") return;
    const pending = { projectScope, tree, outcome: { status: "pending" as const } };
    setRequest(pending);
    let result: ScanOutcome;
    try {
      result = { status: "ready", listeners: await tree.client.scanPorts(tree.project.id) };
    } catch (error) {
      result = { status: "failed", message: messageOf(error) };
    }
    setRequest((current) => (current === pending ? { ...pending, outcome: result } : current));
  };
  return { outcome, start };
}

export function ProjectPorts({
  shell,
  tree,
  scan,
}: {
  shell: Workbench;
  tree: ProjectTree;
  scan: ReturnType<typeof usePortScan>;
}) {
  const { project, client } = tree;
  const store = shell.forwards;
  const { view } = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const state = useSyncExternalStore(store?.subscribe ?? (() => () => {}), () =>
    store?.getSnapshot(),
  );
  const host = view.hosts.find((item) => item.id === project.host);
  const rules = host?.forwards.filter((r) => r.project === project.id && r.id) ?? [];
  const scanning = scan.outcome?.status === "pending";
  const scanError = scan.outcome?.status === "failed" ? scan.outcome.message : "";
  const listeners = scan.outcome?.status === "ready" ? scan.outcome.listeners : undefined;
  const [message, setMessage] = useState("");
  const [pending, setPending] = useState(false);
  useEffect(() => store?.watch(), [store]);
  const changes = async (action: () => Promise<void>) => {
    if (pending) return;
    setPending(true);
    setMessage("");
    try {
      await action();
    } catch (error) {
      setMessage(messageOf(error));
    } finally {
      setPending(false);
    }
  };
  const forward = async (item: ListeningService) => {
    if (!host || !store) return;
    const toHost = destination(item.address);
    const id = crypto.randomUUID();
    const rule: ForwardSpec = {
      id,
      project: project.id,
      label: item.process || "Port " + item.port,
      kind: "local",
      bind: "loopback",
      port: item.port,
      toHost,
      toPort: item.port,
    };
    await shell.hosts.editForward(host.id, { kind: "add", rule });
    await store.start(host.id, id);
  };
  const canForward = !!host && host.protocol !== "telnet" && !!store;
  const where = host
    ? visibleText(host.label)
    : project.host
      ? "a saved host that is unavailable"
      : "This computer";
  return (
    <section
      className="inspector-ports inspector-note inspector-scroll tm-form-actions"
      aria-label="Project services"
    >
      <div className="ports-title">
        <h3>Project services</h3>
        <span>
          {rules.length} {rules.length === 1 ? "forward" : "forwards"}
        </span>
      </div>
      {rules.length === 0 && (
        <div className="ports-empty">
          <strong>No services declared</strong>
          Add a forward to reach a port on {where}.
        </div>
      )}
      <ul className="ports-list">
        {rules.map((rule) => {
          const id = rule.id!;
          const key = ruleKey(host!.id, id);
          const row = state?.running.get(key);
          const running = row?.port != null;
          const starting = store?.isStarting(host!.id, id) ?? false;
          const shape = row?.running ?? rule;
          const bind = endpoint(
            shape.bind === "loopback" ? "localhost" : shape.bind === "any" ? "*" : shape.bind,
            row?.port ?? shape.port,
          );
          const dest = endpoint(shape.toHost ?? "localhost", shape.toPort ?? 0);
          const conflict = row?.failure?.kind === "portInUse" ? row.failure : undefined;
          const error = state?.errors.get(key) ?? row?.failure?.message ?? row?.ended;
          const label = visibleText(rule.label);
          return (
            <li key={id} aria-label={label} className="ports-service">
              <strong className="ports-service-title">
                <WebPage /> {label}
              </strong>
              <div className="ports-route">
                <div>
                  {shape.kind === "dynamic"
                    ? "SOCKS via " + visibleText(host!.label)
                    : "Remote · " + visibleText(shape.kind === "remote" ? bind : dest)}
                </div>
                <div>Local · {visibleText(shape.kind === "remote" ? dest : bind)}</div>
              </div>
              <div className="ports-actions">
                <span data-state={running ? "on" : error || conflict ? "error" : "off"}>
                  {running
                    ? "Forwarding"
                    : starting
                      ? "Starting"
                      : conflict
                        ? "Port in use"
                        : error
                          ? "Error"
                          : "Stopped"}
                </span>
                {error && <p role="alert">{visibleText(error)}</p>}
                {shape.kind === "local" && (
                  <Button size="sm" onClick={() => shell.tabs.openPreview(project, id)}>
                    Open preview
                  </Button>
                )}
                <Button
                  size="sm"
                  disabled={pending || !canForward}
                  onClick={() => void changes(() => store!.toggle(host!.id, id))}
                >
                  {running || starting ? "Stop" : "Start"}
                </Button>
                {conflict && (
                  <Button
                    size="sm"
                    onClick={() => shell.hostActions.openHostTools(host!.id, false, "Tunnels")}
                  >
                    Choose another port
                  </Button>
                )}
              </div>
            </li>
          );
        })}
      </ul>
      <Button
        className="ports-wide"
        icon={<Plus />}
        disabled={!canForward}
        {...(canForward ? {} : { reason: "Forwarding needs a saved SSH host" })}
        onClick={() => shell.hostActions.openHostTools(project.host, false, "Tunnels", project.id)}
      >
        Add forward
      </Button>
      <Button
        className="ports-wide"
        variant="ghost"
        icon={<Refresh />}
        disabled={scanning || !client.scanPorts || (!!project.host && !canForward)}
        onClick={() => void scan.start()}
      >
        {scanError ? "Retry" : "Scan ports"}
      </Button>
      {scanning && <output>Reading listening ports…</output>}
      {scanError && <p role="alert">{visibleText(scanError)}</p>}
      {listeners &&
        (listeners.length === 0 ? (
          <p>No listening ports found.</p>
        ) : (
          <ul aria-label="Listening ports">
            {listeners.map((item) => {
              const needsScope = missingRemoteScope(item.address);
              const linked = rules.some(
                (r) =>
                  r.kind === "local" &&
                  r.toPort === item.port &&
                  destination(r.toHost ?? "localhost") === destination(item.address),
              );
              return (
                <li key={endpoint(item.address, item.port)}>
                  <span>
                    {item.process && <strong>{visibleText(item.process)} </strong>}
                    {visibleText(endpoint(item.address, item.port))}
                  </span>
                  {needsScope && (
                    <small>The remote interface for this link-local address is unknown.</small>
                  )}
                  {canForward && (
                    <Button
                      size="sm"
                      disabled={pending || linked || needsScope}
                      onClick={() => void changes(() => forward(item))}
                    >
                      {linked ? "Added" : "Forward"}
                    </Button>
                  )}
                </li>
              );
            })}
          </ul>
        ))}
      {message && <p role="alert">{visibleText(message)}</p>}
      {pending && state?.prompt && (
        <PromptDialog prompt={state.prompt.prompt} onAnswer={state.prompt.answer} />
      )}
    </section>
  );
}
