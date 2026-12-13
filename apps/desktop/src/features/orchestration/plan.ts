// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { InventoryView } from "@/ipc/preflight.ts";
import type { ProjectView } from "@/ipc/index.ts";
import type { OrchestraPlan, OrchestraTarget } from "@/ipc/orchestra.ts";

export type Host = string | null;
export type Role = "parent" | "worker" | "both";
export type Choice = { enabled: boolean; role: Role };
export type Preferences = ReadonlyMap<string, Choice>;
export type Agent = {
  cli: string;
  name: string;
  command: string;
  role: Role;
  path?: string;
  version?: string | null;
  status?: string;
  reason?: string | null;
};

const supported: Agent[] = [
  { cli: "claude-code", command: "claude", name: "Claude Code", role: "both" },
  { cli: "codex", command: "codex", name: "Codex", role: "both" },
  { cli: "antigravity", command: "agy", name: "Antigravity", role: "both" },
  { cli: "opencode", command: "opencode", name: "OpenCode", role: "worker" },
];

export function catalog(inventory?: InventoryView): Agent[] {
  const probes = inventory?.probes ?? [];
  const entries = supported.map((agent) => {
    const probe = probes.find((row) => row.group === agent.command);
    if (!probe) return agent;
    const item = probe.data[0];
    return {
      ...agent,
      status: probe.status,
      reason: probe.reason,
      ...(item && { path: item.path, version: item.version }),
    };
  });
  const extras = probes.find((row) => row.group === "other-clis");
  for (const item of extras?.data ?? []) {
    if (
      item.name === "gemini" ||
      !item.path ||
      entries.some((agent) => agent.command === item.name)
    )
      continue;
    entries.push({
      cli: "custom",
      command: item.name,
      name: item.name,
      role: "worker",
      status: extras?.status ?? "failed",
      path: item.path,
      version: item.version,
    });
  }
  return entries;
}

export function agentOf(target: OrchestraTarget, agents: Agent[]) {
  return agents.find(
    (item) => item.cli === target.cli && (item.cli !== "custom" || target.executable === item.path),
  );
}

export function agentName(target: OrchestraTarget): string {
  return (
    supported.find((agent) => agent.cli === target.cli)?.name ??
    target.executable?.split(/[\\/]/u).pop() ??
    target.cli
  );
}

export const preferenceKey = (host: Host, agent: Agent) => JSON.stringify([host, agent.command]);
export const rolesKey = "tauminus.orchestration.roles.v1";
export const guideKey = "tauminus.orchestration.guide.v1";

export function readPreferences(storage: Storage | undefined): Preferences {
  try {
    const stored: unknown = JSON.parse(storage?.getItem(rolesKey) ?? "{}");
    if (!stored || typeof stored !== "object") return new Map();
    const result = new Map<string, Choice>();
    for (const [key, value] of Object.entries(stored)) {
      if (typeof value?.enabled === "boolean" && ["parent", "worker", "both"].includes(value?.role))
        result.set(key, { enabled: value.enabled, role: value.role });
    }
    return result;
  } catch {
    return new Map();
  }
}

export function choice(prefs: Preferences, host: Host, agent: Agent): Choice {
  return (
    prefs.get(preferenceKey(host, agent)) ?? {
      enabled: agent.cli !== "custom",
      role: agent.role,
    }
  );
}

export function unavailable(agent: Agent, pref: Choice, index: number) {
  if (!pref.enabled) return "Disabled in CLIs & accounts";
  if (pref.role === (index === 0 ? "worker" : "parent"))
    return pref.role === "worker" ? "Workers only" : "Parents only";
  if (agent.status === "notFound") return "Not installed";
  if (agent.status === "failed") return "Scan failed";
  return undefined;
}

export function assign(target: OrchestraTarget, agent?: Agent): OrchestraTarget {
  return {
    hostId: target.hostId,
    projectId: target.projectId,
    cli: agent?.cli ?? "",
    model: "",
    fallbackModels: [],
    ...(agent?.cli === "custom" && agent.path && { executable: agent.path }),
    ...(target.task && { task: target.task }),
    ...(target.worktree && { worktree: true }),
  };
}

export function defaultTarget(
  host: Host,
  projectId: string,
  index: number,
  preferences: Preferences,
  agents = supported,
) {
  const eligible = agents.filter(
    (item) => item.cli !== "custom" && !unavailable(item, choice(preferences, host, item), index),
  );
  const desired = index === 0 ? "claude-code" : "codex";
  const installed = eligible.filter((item) => item.status === "found");
  const candidates = installed.length > 0 ? installed : eligible;
  return assign(
    { hostId: host, projectId, cli: "", model: "", fallbackModels: [] },
    candidates.find((item) => item.cli === desired) ?? candidates[0],
  );
}

export const roleName = (index: number) => (index === 0 ? "Parent" : "Worker " + index);
export const maxWorkers = 6;
export const maxTask = 8192;
export const maxFallbacks = 5;

export function taskIssue(text: string) {
  if (new TextEncoder().encode(text.trim()).length > maxTask)
    return "Shorten the text to 8,192 bytes or less.";
  if (/[^\P{Cc}\n\r\t]|[\u202a-\u202e\u2066-\u2069]/u.test(text.trim()))
    return "Remove control characters from the text.";
  return undefined;
}

function validLabel(text: string) {
  return text.length <= 180 && !text.startsWith("-") && /^[a-z0-9._:+/@-]*$/iu.test(text);
}

export function modelIssue(target: OrchestraTarget) {
  const models = [target.model, ...target.fallbackModels].map((item) => item.trim());
  if (!validLabel(target.profile?.trim() ?? ""))
    return "Use a profile or agent name without spaces, up to 180 characters.";
  if (!models.every(validLabel)) return "Use model IDs without spaces, up to 180 characters.";
  if (target.cli !== "opencode") return undefined;
  if (models.length === 1 && !models[0]) return undefined;
  if (models.some((item) => !/^[^/]+\/.+$/u.test(item)))
    return "Use provider/model for each OpenCode model.";
  const providers = models.map((item) => item.slice(0, item.indexOf("/")).toLowerCase());
  if (new Set(providers).size !== models.length)
    return "Choose a different provider for each fallback.";
  return undefined;
}

export type Destination = { id: Host; name: string; connected: boolean; prod: boolean };
export function projectOptions(projects: readonly ProjectView[], host: Host) {
  return projects.filter(
    (p) => p.host === host && p.hostKnown && (!p.home || host === null) && p.path,
  );
}

export function issue(
  target: OrchestraTarget,
  index: number,
  hosts: Destination[],
  projects: readonly ProjectView[],
  prefs: Preferences,
  inventory: InventoryView | undefined,
) {
  const host = hosts.find((h) => h.id === target.hostId);
  if (!host?.connected) return "Connect the SSH host first.";
  const system = inventory?.probes.find((p) => p.group === "os" && p.status === "found")?.data[0]
    ?.name;
  if (host.id && system && /windows/iu.test(system)) return "Choose a POSIX SSH host.";
  const selected = projectOptions(projects, target.hostId).find((p) => p.id === target.projectId);
  if (!selected) return "Choose a project or Home on this computer.";
  if (selected.home && target.worktree) return "Choose a saved Git project for a worktree.";
  if (!inventory?.probes.length) return "Scan CLIs on this host.";
  const agent = agentOf(target, catalog(inventory));
  if (!agent) return "Choose a CLI.";
  return (
    unavailable(agent, choice(prefs, target.hostId, agent), index) ??
    (agent.status !== "found" || !agent.path ? "Scan CLIs on this host." : undefined) ??
    modelIssue(target) ??
    taskIssue(target.task ?? "")
  );
}

export function planOf(prompt: string, targets: OrchestraTarget[]): OrchestraPlan {
  const [parent, ...workers] = targets.map((target) => ({
    ...target,
    model: target.model.trim(),
    fallbackModels: target.fallbackModels.map((item) => item.trim()),
    ...(target.profile !== undefined && { profile: target.profile.trim() }),
    ...(target.task !== undefined && { task: target.task.trim() }),
  }));
  if (!parent || !workers.length || workers.length > maxWorkers)
    throw new Error("Choose a parent and one to six workers.");
  return { parent, workers, prompt: prompt.trim() };
}
