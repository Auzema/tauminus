// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Add host, steps 3 to 5 (spec 4.4, 4.5): what Preflight found, the choices
// of Choose environment, and when Ready may show. Pure functions over the
// shared inventory the backend's preflight stores; nothing here reaches a host.

import type { InventoryView, ProjectView } from "@/ipc/index.ts";

export type Probe = InventoryView["probes"][number];
export type Fact = Probe["data"][number];

/** One check's name with why it failed or does not apply. */
interface CheckNote {
  check: string;
  reason: string;
}

interface AgentFound {
  name: string;
  version: string | null;
  signedIn: string;
}

/** What one preflight found, read for the Add host steps. */
export interface PreflightFacts {
  /** `Linux 6.12 (x86_64)`, when the check read it. */
  os: string | undefined;
  /** Shells a successful check found; none from a failed one. */
  shells: readonly Fact[];
  login: Fact | undefined;
  agents: readonly AgentFound[];
  unsupported: readonly CheckNote[];
  failed: readonly CheckNote[];
}

/** The checks' names, as Settings shows them. */
const CHECK_NAME: Record<string, string> = {
  os: "System",
  shells: "Shells",
  access: "Account",
  claude: "Claude Code",
  codex: "Codex",
  opencode: "OpenCode",
  gemini: "Gemini CLI",
};

const AGENT_GROUPS = ["claude", "codex", "opencode", "gemini"] as const;

const checkName = (group: string) => CHECK_NAME[group] ?? group;
const AGENT_NAMES = new Set<string>(AGENT_GROUPS.map(checkName));

/** `1.0` from `codex 1.0`: the CLI's own name is shown once, as its check names it. */
function versionOnly(fact: Fact): string | null {
  if (!fact.version) return null;
  const rest = fact.version.startsWith(`${fact.name} `)
    ? fact.version.slice(fact.name.length + 1).trim()
    : fact.version;
  return rest || null;
}

/** Reads one stored inventory. A check that never ran counts as failed. O(probes x facts). */
export function readPreflight(inventory: InventoryView): PreflightFacts {
  const byGroup = new Map(inventory.probes.map((p) => [p.group, p]));
  const found = (group: string) => {
    const probe = byGroup.get(group);
    return probe?.status === "found" ? probe.data : [];
  };
  const system = found("os")[0];
  const shells = found("shells");
  const failed: CheckNote[] = inventory.probes
    .filter((p) => p.status === "failed")
    .map((p) => ({ check: checkName(p.group), reason: p.reason ?? "the check failed" }));
  if (inventory.probes.length === 0) failed.push({ check: "Preflight", reason: "no check ran" });
  // No terminal could start: the check is not clean, whatever its status.
  else if (shells.length === 0 && byGroup.get("shells")?.status !== "failed") {
    failed.push({ check: "Shells", reason: "no shell found" });
  }
  return {
    os: system
      ? `${system.name}${system.version ? ` ${system.version}` : ""}${system.path ? ` (${system.path})` : ""}`
      : undefined,
    shells,
    login: shells.find((s) => s.login),
    agents: AGENT_GROUPS.flatMap((group) =>
      found(group).map((d) => ({
        name: checkName(group),
        version: versionOnly(d),
        signedIn: d.signedIn,
      })),
    ),
    unsupported: inventory.probes
      .filter((p) => p.status === "unsupported")
      .map((p) => ({ check: checkName(p.group), reason: p.reason ?? "no check available" })),
    failed,
  };
}

/** `zsh 5.9` from a fact whose version may already carry its name. */
export function described(fact: Fact): string {
  if (!fact.version) return fact.name;
  return fact.version.startsWith(fact.name) ? fact.version : `${fact.name} ${fact.version}`;
}

/** The host's chosen default when the check still finds it, else its login shell. */
export function firstShell(facts: PreflightFacts, chosen: string | null): string | undefined {
  if (chosen !== null && facts.shells.some((s) => s.path === chosen)) return chosen;
  return facts.login?.path ?? facts.shells[0]?.path;
}

/**
 * The shell to store as the host's default, or `undefined` when new
 * terminals already start it: its chosen default, else its login shell.
 */
export function shellToSave(inventory: InventoryView, shell: string): string | undefined {
  const now = firstShell(readPreflight(inventory), inventory.defaultShell);
  return shell === now ? undefined : shell;
}

/** Where steps 3 to 5 stand. */
export interface EnvironmentState {
  /** The host's key was accepted and the try signed in. */
  accepted: boolean;
  facts?: PreflightFacts;
  shell?: string;
  failure?: string;
}

/** Ready shows only after a verified key, a clean preflight and no failure (4.4-R8). */
export function canBeReady(state: EnvironmentState): boolean {
  return (
    state.accepted &&
    state.facts?.failed.length === 0 &&
    state.failure === undefined &&
    state.shell !== undefined
  );
}

const SIGNED_IN: Record<string, string> = {
  signedIn: " (signed in)",
  signedOut: " (signed out)",
};

/** The agents found, then those whose check did not run: absent is not the same as unchecked. */
export function agentsSummary(facts: PreflightFacts): string {
  const found =
    facts.agents.length === 0
      ? "None found"
      : facts.agents
          .map((a) => `${a.name}${a.version ? ` ${a.version}` : ""}${SIGNED_IN[a.signedIn] ?? ""}`)
          .join(", ");
  const unchecked = facts.unsupported.filter((u) => AGENT_NAMES.has(u.check)).map((u) => u.check);
  return unchecked.length > 0 ? `${found}; not checked: ${unchecked.join(", ")}` : found;
}

/** The first project of a new host is its home folder. */
export const homeProjectName = (label: string) => `Home on ${label}`;

/** The shell's file name, for copy. */
const shellBase = (path: string) => path.split(/[\\/]/).pop() || path;

/** Host names keep their own case, so they never start a sentence. */
export const addedMessage = (label: string, shell: string) =>
  `Added ${label}. New terminals start ${shellBase(shell)}.`;

/** Said when the dialog closes on steps 3 to 5: the host is saved; before Ready its check can go on. */
export const leftMessage = (label: string, checked: boolean) =>
  checked
    ? `Saved ${label}. Its environment is checked.`
    : `Saved ${label}. Check its environment from its settings to finish.`;

/** The host's first project in the tree's order, or `undefined` when it has none. O(P). */
export function hostProject(
  projects: readonly ProjectView[],
  hostId: string,
): ProjectView | undefined {
  let first: ProjectView | undefined;
  for (const p of projects) {
    if (p.host === hostId && (!first || p.order < first.order)) first = p;
  }
  return first;
}
