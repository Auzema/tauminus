// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { act } from "react";
import { afterEach, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { AgentsList, type OpenRow } from "@/features/agents/AgentsRegion.tsx";
import { agentKeyId, type AgentKeyView } from "@/ipc/agents.ts";
import { FakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { listOrchestras, type OrchestraNode, type OrchestraRun } from "@/ipc/orchestra.ts";

vi.mock("@/ipc/orchestra.ts", () => ({ listOrchestras: vi.fn<typeof listOrchestras>() }));

const first = { hostId: null, instance: "tmux:1:1", runtimeId: "$1" };
const second = { ...first, runtimeId: "$2" };
const parents = () => page.getByRole("button", { name: /^Review\. Claude Code,/u });
const child = (id: string) => page.getByRole("button", { name: id, exact: true });

function worker(id: string, phase: OrchestraNode["phase"] = "running"): OrchestraNode {
  return {
    id,
    phase,
    cli: "opencode",
    hostId: null,
    projectId: "site",
    model: "sample/coder",
    fallbackModels: [],
    output: "",
    error: "",
    events: [],
    startedMs: 1,
    path: "/work/site",
    branch: "fix/dialog",
    diff: "",
  };
}

function batch(
  id: string,
  parentKey: AgentKeyView | null,
  ...workers: OrchestraNode[]
): OrchestraRun {
  return {
    id,
    ...(parentKey && { parentKey }),
    parent: { ...worker("lead"), cli: "claude-code" },
    prompt: "Review this change",
    workers,
  };
}

let shell: Workbench;
afterEach(() => {
  shell?.dispose();
  vi.restoreAllMocks();
  vi.mocked(listOrchestras).mockReset();
});

async function show(runs: OrchestraRun[], phone = false) {
  const agents = new FakeAgents();
  agents.restore(first, "claude-code");
  agents.restore(second, "claude-code");
  shell = new Workbench({
    sessions: fakeSessions,
    projects: fakeProjects(),
    hosts: fakeHosts(),
    agentSessions: agents,
    vault: fakeVault(),
    userAgent: "test",
    storage: sessionStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  const names = new Map([
    [agentKeyId(first), "Review"],
    [agentKeyId(second), "Review"],
  ]);
  vi.spyOn(shell.tabNames, "getAgentNames").mockReturnValue(names);
  vi.mocked(listOrchestras).mockResolvedValue(runs);
  const open = vi.fn<(target: OpenRow) => void>();
  await render(
    <div style={{ width: 280 }}>
      <AgentsList
        store={shell.agentSessions!}
        shell={shell}
        phone={phone}
        open={open}
        opening={null}
      />
    </div>,
  );
  return { agents, open };
}

async function update(...runs: OrchestraRun[]) {
  vi.mocked(listOrchestras).mockResolvedValue(runs);
  await act(async () => {
    window.dispatchEvent(new Event("tauminus-runs-changed"));
    await Promise.resolve();
  });
}

it("nests five workers under the exact runtime even when both Claude sessions have the same title", async () => {
  const ids = ["worker-1", "worker-2", "worker-3", "worker-4", "worker-5"];
  const { open } = await show([
    batch("a", first, ...ids.map((id) => worker(id))),
    batch("b", second, { ...worker("worker-7"), cli: "codex" }),
    batch("legacy", null, worker("unowned")),
    batch("remote", { ...first, hostId: "other" }, worker("other-host")),
    batch("stale", { ...first, instance: "tmux:2:1" }, worker("other-instance")),
  ]);
  await expect.element(child("worker-5")).toBeVisible();
  expect(parents().elements()).toHaveLength(2);
  const children = (index: number) =>
    Array.from(
      parents().nth(index).element().closest("li")!.querySelectorAll(":scope > ul button"),
      (button) => button.textContent,
    );
  expect(children(0)).toEqual(ids);
  expect(children(1)).toEqual(["worker-7"]);
  expect(page.getByRole("button", { name: "Orchestration" }).elements()).toHaveLength(0);
  expect(page.getByRole("region", { name: "Orchestration runs" }).elements()).toHaveLength(0);
  expect(page.getByRole("button", { name: /^worker-/u }).elements()).toHaveLength(6);
  const fifth = child("worker-5");
  expect(fifth.element().querySelector("[data-mark]")?.getAttribute("data-mark")).toBe("OpenCode");
  expect(child("worker-7").element().querySelector("[data-mark]")?.getAttribute("data-mark")).toBe(
    "Codex",
  );
  const details = "OpenCode · This computer · fix/dialog · sample/coder · running";
  await expect.element(fifth).toHaveAttribute("data-tip", details);
  await expect.element(fifth).toHaveAccessibleDescription(details);

  const parent = parents().nth(0);
  await parent.click();
  await expect.element(parent).toHaveAttribute("aria-expanded", "false");
  await expect.element(fifth).not.toBeInTheDocument();
  await expect.element(child("worker-7")).toBeVisible();
  expect(open).not.toHaveBeenCalled();
  await parent.click();
  shell.setState({ ...shell.getState(), navSheet: true });
  await fifth.click();
  expect(shell.getState().navSheet).toBe(false);
  expect(shell.getState().orchestrationOpen).toEqual({ runId: "a", node: 5 });
  await child("worker-7").click();
  expect(shell.getState().orchestrationOpen).toEqual({ runId: "b", node: 1 });
});

it("respects a manual fold until a new batch and keeps all results after the last worker finishes", async () => {
  const one = batch("one", first, worker("worker-3", "queued"));
  const two = batch("two", first, worker("worker-6"), worker("worker-7", "retrying"));
  const { agents } = await show([one]);
  const parent = parents().nth(0);
  await expect.element(child("worker-3")).toBeVisible();
  await parent.click();
  const running = batch("one", first, worker("worker-3"));
  await update(running);
  agents.report(first, { activity: "working" });
  await expect.element(page.getByRole("heading", { name: "In progress (1)" })).toBeVisible();
  await expect.element(parent).toHaveAttribute("aria-expanded", "false");

  await update(two, running);
  await expect.element(parent).toHaveAttribute("aria-expanded", "true");
  await expect.element(child("worker-3")).toBeVisible();
  await child("worker-7").click();
  expect(shell.getState().orchestrationOpen).toEqual({ runId: "two", node: 2 });
  const done = batch("two", first, worker("worker-6", "stopped"), worker("worker-7", "failed"));
  await update(done, running);
  await expect.element(child("worker-7")).toBeVisible();
  child("worker-3").element().focus();
  const last = batch("one", first, worker("worker-3", "completed"));
  await update(done, last);
  await expect.element(parent).toHaveAttribute("aria-expanded", "false");
  await expect.element(parent).toHaveFocus();
  await expect.element(child("worker-7")).not.toBeInTheDocument();
  await userEvent.keyboard("{Enter}");
  await update({ ...done }, { ...last });
  await expect.element(child("worker-7")).toBeVisible();
  expect(child("worker-7").element().getAttribute("data-tip")).toContain("failed");
  await child("worker-3").click();
  expect(shell.getState().orchestrationOpen).toEqual({ runId: "one", node: 1 });
});

it("allows keyboard disclosure and keeps Open for the parent and direct clicks for ordinary sessions", async () => {
  const { open } = await show([batch("one", first, worker("worker-1", "completed"))]);
  const parent = parents().nth(0);
  await expect.element(parent).toHaveAttribute("aria-expanded", "false");
  parent.element().focus();
  await userEvent.keyboard("{ArrowRight}{ArrowRight}");
  await expect.element(child("worker-1")).toHaveFocus();
  await userEvent.keyboard("{ArrowLeft}{ArrowLeft}");
  await expect.element(parent).toHaveFocus();
  await expect.element(parent).toHaveAttribute("aria-expanded", "false");
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  await page.getByRole("menuitem", { name: "Open", exact: true }).click();
  expect(open).toHaveBeenCalledExactlyOnceWith(
    expect.objectContaining({ row: expect.objectContaining({ key: first }) }),
  );
  await parents().nth(1).click();
  expect(open).toHaveBeenLastCalledWith(
    expect.objectContaining({ row: expect.objectContaining({ key: second }) }),
  );
});

it("keeps phone worker buttons outside the parent's swipe and action controls", async () => {
  const { open } = await show([batch("phone", second, worker("worker-42"))], true);
  const parent = parents().nth(1);
  await expect.element(child("worker-42")).toBeVisible();
  await parent.click();
  await expect.element(child("worker-42")).not.toBeInTheDocument();
  await parent.click();
  await child("worker-42").click();
  expect(shell.getState().orchestrationOpen).toEqual({ runId: "phone", node: 1 });
  expect(open).not.toHaveBeenCalled();
});
