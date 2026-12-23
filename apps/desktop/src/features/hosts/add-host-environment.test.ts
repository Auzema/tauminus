// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { InventoryView, ProjectView } from "@/ipc/index.ts";

import {
  type Fact,
  type Probe,
  type EnvironmentState,
  addedMessage,
  agentsSummary,
  canBeReady,
  firstShell,
  hostProject,
  homeProjectName,
  readPreflight,
  shellToSave,
} from "./add-host-environment.ts";

const fact = (name: string, version: string | null, extra: Partial<Fact> = {}): Fact => ({
  name,
  path: `/usr/bin/${name}`,
  version,
  signedIn: "unknown",
  login: false,
  args: [],
  observedMs: 1,
  ...extra,
});

const probe = (
  group: string,
  status: string,
  data: Fact[] = [],
  reason: string | null = null,
): Probe => ({ group, status, reason, checkedMs: 1, observedMs: 1, data });

function inventory(probes: Probe[], defaultShell: string | null = null): InventoryView {
  return { probes, defaultShell, agents: null, products: [] };
}

const BASH = fact("bash", "bash 5.2", { path: "/bin/bash", login: true });
const ZSH = fact("zsh", "zsh 5.9", { path: "/usr/bin/zsh" });

const CLEAN = inventory([
  probe("os", "found", [fact("Linux", "6.12", { path: "x86_64" })]),
  probe("shells", "found", [BASH, ZSH]),
  probe("access", "found", [fact("dev", null)]),
  probe("claude", "notFound", [], "not installed"),
  probe("codex", "found", [fact("codex", "codex 1.0", { signedIn: "signedIn" })]),
  probe("opencode", "unsupported", [], "needs a newer glibc"),
]);

const NO_AGENTS = inventory([probe("shells", "found", [BASH])]);

describe("readPreflight", () => {
  it("lists shells with the login shell, agents found and unsupported checks", () => {
    const facts = readPreflight(CLEAN);
    expect(facts.os).toBe("Linux 6.12 (x86_64)");
    expect(facts.shells.map((s) => s.path)).toEqual(["/bin/bash", "/usr/bin/zsh"]);
    expect(facts.login?.path).toBe("/bin/bash");
    expect(facts.agents).toEqual([{ name: "Codex", version: "1.0", signedIn: "signedIn" }]);
    expect(facts.unsupported).toEqual([{ check: "OpenCode", reason: "needs a newer glibc" }]);
    expect(facts.failed).toEqual([]);
  });

  it("names every failed check with its reason, and keeps no shell from a failed check", () => {
    const facts = readPreflight(
      inventory([
        probe("shells", "failed", [BASH], "timed out"),
        probe("access", "failed", [], null),
      ]),
    );
    expect(facts.failed).toEqual([
      { check: "Shells", reason: "timed out" },
      { check: "Account", reason: "the check failed" },
    ]);
    expect(facts.shells).toEqual([]);
  });

  it("counts no shell found as a failed check: no terminal could start", () => {
    expect(readPreflight(inventory([probe("shells", "found", [])])).failed).toEqual([
      { check: "Shells", reason: "no shell found" },
    ]);
    expect(readPreflight(inventory([probe("os", "found", [])])).failed).toEqual([
      { check: "Shells", reason: "no shell found" },
    ]);
  });

  it("counts a check that never ran as failed, so an empty inventory is never clean", () => {
    expect(readPreflight(inventory([])).failed).toEqual([
      { check: "Preflight", reason: "no check ran" },
    ]);
  });
});

describe("first choices", () => {
  it("starts from the host's chosen default shell, else its login shell", () => {
    expect(firstShell(readPreflight(CLEAN), null)).toBe("/bin/bash");
    expect(firstShell(readPreflight(CLEAN), "/usr/bin/zsh")).toBe("/usr/bin/zsh");
    // A default the check no longer finds is not offered.
    expect(firstShell(readPreflight(CLEAN), "/bin/fish")).toBe("/bin/bash");
  });

  it("saves the shell only when it differs from what new terminals start now", () => {
    expect(shellToSave(CLEAN, "/bin/bash")).toBeUndefined();
    expect(shellToSave(CLEAN, "/usr/bin/zsh")).toBe("/usr/bin/zsh");
    expect(shellToSave(inventory(CLEAN.probes, "/usr/bin/zsh"), "/usr/bin/zsh")).toBeUndefined();
  });
});

describe("canBeReady", () => {
  const ready: EnvironmentState = {
    accepted: true,
    facts: readPreflight(CLEAN),
    shell: "/bin/bash",
  };

  it("holds with an accepted key, a clean preflight, a shell and no failure", () => {
    expect(canBeReady(ready)).toBe(true);
  });

  it("never holds after a failed check, a failure, or without a key or a shell", () => {
    expect(canBeReady({ ...ready, accepted: false })).toBe(false);
    expect(canBeReady({ ...ready, failure: "The default shell was not saved" })).toBe(false);
    expect(canBeReady({ ...ready, facts: readPreflight(inventory([])) })).toBe(false);
    const { facts: _f, ...noFacts } = ready;
    expect(canBeReady(noFacts)).toBe(false);
    const { shell: _s, ...noShell } = ready;
    expect(canBeReady(noShell)).toBe(false);
  });
});

describe("Ready summary", () => {
  it("lists the agents found, or says none", () => {
    expect(agentsSummary(readPreflight(NO_AGENTS))).toBe("None found");
    // A check that did not run found nothing, and says so.
    const skipped = inventory([
      probe("shells", "found", [BASH]),
      probe("claude", "unsupported", [], "needs a newer glibc"),
    ]);
    expect(agentsSummary(readPreflight(skipped))).toBe("None found; not checked: Claude Code");
    expect(agentsSummary(readPreflight(CLEAN))).toBe(
      "Codex 1.0 (signed in); not checked: OpenCode",
    );
  });

  it("names the first project and the toast after the host, in its own case", () => {
    expect(homeProjectName("lab")).toBe("Home on lab");
    expect(addedMessage("lab", "/usr/bin/zsh")).toBe("Added lab. New terminals start zsh.");
  });
});

const project = (id: string, host: string | null, order: number): ProjectView => ({
  id,
  host,
  hostKnown: true,
  path: `/srv/${id}`,
  name: id,
  origin: { kind: "manual" },
  order,
  home: false,
});

describe("hostProject", () => {
  it("finds the host's first project, and none for a host without one", () => {
    const projects = [project("p1", null, 0), project("p3", "h1", 1), project("p2", "h1", 0)];
    expect(hostProject(projects, "h1")?.id).toBe("p2");
    expect(hostProject(projects, "h2")).toBeUndefined();
  });
});
