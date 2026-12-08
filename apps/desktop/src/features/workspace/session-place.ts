// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { HostView, ProjectView, SessionSpec } from "@/ipc/index.ts";

/**
 * Where the host tree lists a tab: a host and a project there, or no
 * project. `hostLabel` is the host's name as the tab's panes know it, for
 * a host the hosts store does not list.
 */
export interface TabPlace {
  readonly host: string | null;
  readonly project: string | null;
  readonly hostLabel?: string;
}

/** Which strip a tab shows in: where the host tree lists it. O(1). */
export function groupKey(place: TabPlace): string {
  return `${place.host ?? ""}\u0000${place.project ?? ""}`;
}

/** A tab's host and project as one key. */
export function placeKey(host: string | null, project: string): string {
  return `${host ?? ""}/${project}`;
}

/** What opens a saved host, by its protocol, or why it cannot open. */
export function serialDevice(path: string): string {
  return /^com[0-9]+$/iu.test(path) ? path.toUpperCase() : path;
}

export function localSpec(project: string, shell: string | undefined): SessionSpec {
  return shell === undefined ? { kind: "local", project } : { kind: "local", project, shell };
}

export function specFor(host: HostView): SessionSpec | string {
  if (host.protocol === "telnet") {
    if (host.problem) return host.problem;
    return { kind: "telnet", hostId: host.id, label: host.label };
  }
  if (host.protocol === "mosh") {
    // A routed host keeps its SSH target for files, not for Mosh.
    if (host.problem) return host.problem;
    if (!host.target) return "cannot connect";
    return { kind: "mosh", hostId: host.id, label: host.label };
  }
  if (!host.target) return host.problem ?? "cannot connect";
  return {
    kind: "host",
    hostId: host.id,
    label: host.label,
    target: host.target,
  };
}

export function plainSshSpec(host: HostView): Extract<SessionSpec, { kind: "host" }> | undefined {
  if (host.protocol !== "ssh" || !host.target) return undefined;
  return { kind: "host", hostId: host.id, label: host.label, target: host.target, plain: true };
}

/** The protocols whose panes are a saved host's only connection. */
export type PaneProtocol = "telnet" | "mosh";

/** Whether `spec` is a pane of saved host `hostId` opened over `protocol`. O(1). */
export function paneOf(spec: SessionSpec, hostId: string, protocol: PaneProtocol): boolean {
  return spec.kind === protocol && spec.hostId === hostId;
}

/** The saved host a pane opened, whatever its protocol. */
export function savedHostId(spec: SessionSpec | undefined): string | undefined {
  if (spec?.kind === "plain-agent") return spec.hostId ?? undefined;
  return spec?.kind === "host" ||
    spec?.kind === "telnet" ||
    spec?.kind === "mosh" ||
    spec?.kind === "runtime" ||
    spec?.kind === "runtime-new"
    ? spec.hostId
    : undefined;
}

/**
 * The saved host a pane's session runs on, with the name the pane knows it
 * by, also for a restored pane that could not open. This computer, a
 * serial port and a connection typed in by hand give nothing.
 */
export function sessionHost(
  spec: SessionSpec | undefined,
): { readonly id: string; readonly label: string } | undefined {
  const id = savedHostId(spec);
  if (id !== undefined && spec && "label" in spec) return { id, label: spec.label };
  if (spec?.kind === "unavailable" && spec.saved.kind === "host") {
    return { id: spec.saved.hostId, label: spec.label };
  }
  if (
    spec?.kind === "unavailable" &&
    spec.saved.kind === "unavailable" &&
    (spec.saved.reason === "plainAgent" || spec.saved.reason === "plainAgentExited") &&
    spec.saved.conversation?.hostId
  ) {
    return { id: spec.saved.conversation.hostId, label: spec.label };
  }
  return undefined;
}

/**
 * The folder of the project a pane's session runs in, for the prod guard's
 * question. A shell of This computer records its project; a saved host's
 * session is in the tab's project only when the tab is placed on that
 * host. Any other pane has no project, and the tab's is never borrowed:
 * a split can hold panes of other projects. O(P).
 */
export function paneProjectPath(
  spec: SessionSpec | undefined,
  tab: { readonly host: string | null; readonly project: string },
  projects: readonly ProjectView[],
): string | undefined {
  let host: string | null;
  let id: string;
  if (spec?.kind === "local") {
    host = null;
    id = spec.project;
  } else {
    const saved = savedHostId(spec);
    if (saved === undefined || saved !== tab.host) return undefined;
    host = saved;
    id = tab.project;
  }
  return projects.find((p) => p.host === host && p.id === id)?.path || undefined;
}
