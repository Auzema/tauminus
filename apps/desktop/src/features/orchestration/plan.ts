// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { InventoryView } from "@/ipc/preflight.ts";
import type { OrchestraTarget } from "@/ipc/orchestra.ts";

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

export const roleName = (index: number) => (index === 0 ? "Parent" : "Worker " + index);
export const maxTask = 8192;

export function taskIssue(text: string) {
  if (new TextEncoder().encode(text.trim()).length > maxTask)
    return "Shorten the text to 8,192 bytes or less.";
  if (/[^\P{Cc}\n\r\t]|[\u202a-\u202e\u2066-\u2069]/u.test(text.trim()))
    return "Remove control characters from the text.";
  return undefined;
}

export type Destination = { id: Host; name: string; connected: boolean; prod: boolean };
