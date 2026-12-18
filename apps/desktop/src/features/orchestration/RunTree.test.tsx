// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { cleanup, render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { AgentsList, type OpenRow } from "@/features/agents/AgentsRegion.tsx";
import { agentKeyId, type AgentKeyView } from "@/ipc/agents.ts";
import { FakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import {
  deleteOrchestraWorker,
  listOrchestras,
  readWorkerTerminal,
  sendWorkerKeys,
  stopOrchestra,
  type OrchestraNode,
  type OrchestraRun,
} from "@/ipc/orchestra.ts";

vi.mock("@/ipc/orchestra.ts", () => ({
  deleteOrchestraWorker: vi.fn<typeof deleteOrchestraWorker>(),
  listOrchestras: vi.fn<typeof listOrchestras>(),
  readWorkerTerminal: vi.fn<typeof readWorkerTerminal>(),
  sendWorkerKeys: vi.fn<typeof sendWorkerKeys>(),
  stopOrchestra: vi.fn<typeof stopOrchestra>(),
}));

const first = { hostId: null, instance: "tmux:1:1", runtimeId: "$1" };
const second = { ...first, runtimeId: "$2" };
const parents = () => page.getByRole("button", { name: /^Review\. Claude Code,/u });
const child = (id: string) => page.getByRole("button", { name: id, exact: true });
const dialog = (id: string) => page.getByRole("dialog", { name: "Worker terminal · " + id });
const noTerminal = (id: string) =>
  dialog(id).getByText("No terminal is attached. This view updates if one opens.", { exact: true });
const details = () => page.getByRole("button", { name: "Full details" });
const hide = () => page.getByRole("button", { name: "Hide", exact: true });
const stop = () => page.getByRole("button", { name: "Stop worker" });
const remove = () => page.getByRole("button", { name: "Delete worker" });
const rows = () => document.querySelector(".worker-terminal .xterm-rows")?.textContent;
const input = () => document.querySelector<HTMLTextAreaElement>(".worker-terminal textarea")!;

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
afterEach(async () => {
  try {
    if (document.querySelector(".worker-dialog")) await hide().click();
  } finally {
    // The browser renderer normally unmounts before the next test. Release the
    // list's poll now, while its IPC mocks and workbench are still available.
    await cleanup();
    shell?.dispose();
    vi.restoreAllMocks();
    vi.resetAllMocks();
  }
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
  const view = await render(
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
  return { agents, open, view };
}

function update(...runs: OrchestraRun[]) {
  vi.mocked(listOrchestras).mockResolvedValue(runs);
  window.dispatchEvent(new Event("tauminus-runs-changed"));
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
  const hint = "OpenCode · This computer · fix/dialog · sample/coder · running";
  await expect.element(fifth).toHaveAttribute("data-tip", hint);
  await expect.element(fifth).toHaveAccessibleDescription(hint);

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
  await expect.element(dialog("worker-5")).toBeVisible();
  await expect.element(noTerminal("worker-5")).toBeVisible();
  expect(shell.getState().orchestrationOpen).toBeFalsy();
  expect(readWorkerTerminal).not.toHaveBeenCalled();
  await details().click();
  expect(shell.getState().orchestrationOpen).toEqual({ runId: "a", node: 5 });
  shell.setState({ ...shell.getState(), orchestrationOpen: false });
  await child("worker-7").click();
  await expect
    .element(dialog("worker-7"))
    .toHaveAccessibleDescription("Codex · This computer · sample/coder");
  await details().click();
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
  update(running);
  await expect.element(parent).toHaveAttribute("aria-expanded", "false");
  agents.report(first, { activity: "working" });
  await expect.element(page.getByRole("heading", { name: "In progress (1)" })).toBeVisible();
  await expect.element(parent).toHaveAttribute("aria-expanded", "false");

  update(two, running);
  await expect.element(parent).toHaveAttribute("aria-expanded", "true");
  await expect.element(child("worker-3")).toBeVisible();
  await child("worker-7").click();
  await expect.element(dialog("worker-7").getByText("Retrying", { exact: true })).toBeVisible();
  await details().click();
  expect(shell.getState().orchestrationOpen).toEqual({ runId: "two", node: 2 });
  shell.setState({ ...shell.getState(), orchestrationOpen: false });
  const done = batch("two", first, worker("worker-6", "stopped"), worker("worker-7", "failed"));
  update(done, running);
  await expect
    .element(child("worker-7"))
    .toHaveAccessibleDescription("OpenCode · This computer · fix/dialog · sample/coder · failed");
  await expect.element(child("worker-7")).toBeVisible();
  child("worker-3").element().focus();
  const last = batch("one", first, worker("worker-3", "completed"));
  update(done, last);
  await expect.element(parent).toHaveAttribute("aria-expanded", "false");
  await expect.element(parent).toHaveFocus();
  await expect.element(child("worker-7")).not.toBeInTheDocument();
  await userEvent.keyboard("{Enter}");
  update({ ...done }, { ...last });
  await expect.element(child("worker-7")).toBeVisible();
  expect(child("worker-7").element().getAttribute("data-tip")).toContain("failed");
  await child("worker-3").click();
  await expect
    .element(
      dialog("worker-3").getByText("No terminal output is available for this worker.", {
        exact: true,
      }),
    )
    .toBeVisible();
  expect(stop().elements()).toHaveLength(0);
  expect(remove().elements()).toHaveLength(0);
  expect(readWorkerTerminal).not.toHaveBeenCalled();
  await details().click();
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
  await expect.element(dialog("worker-42")).toBeVisible();
  await hide().click();
  await expect.element(child("worker-42")).toHaveFocus();
  expect(shell.getState().orchestrationOpen).toBeFalsy();
  expect(stopOrchestra).not.toHaveBeenCalled();
  expect(open).not.toHaveBeenCalled();
});

it("keeps keys, Stop and full details on the original worker across batches and group moves", async () => {
  const target = { ...worker("worker-7"), terminal: true, hostId: "build-host" };
  const run = batch("original", first, worker("worker-6"), target);
  const { agents, open } = await show([run]);
  vi.mocked(readWorkerTerminal).mockImplementation(async (_run, _id, offset) => ({
    generation: 12,
    offset: 5,
    data: offset ? "" : btoa("Ready"),
    reset: false,
    live: true,
    cols: 100,
    rows: 28,
  }));
  await child(target.id).click();
  const terminal = dialog(target.id);
  await expect.poll(rows).toContain("Ready");
  await expect
    .element(terminal)
    .toHaveAccessibleDescription("OpenCode · build-host · sample/coder");
  expect(terminal.element().textContent).toContain("fix/dialog  /work/site");
  expect(readWorkerTerminal).toHaveBeenNthCalledWith(1, "original", "worker-7", 0);
  await hide().click();
  await expect.element(terminal).not.toBeInTheDocument();
  expect(stopOrchestra).not.toHaveBeenCalled();
  expect(shell.getState().orchestrationOpen).toBeFalsy();
  vi.mocked(readWorkerTerminal).mockClear();
  await child(target.id).click();
  await expect.poll(rows).toContain("Ready");
  expect(readWorkerTerminal).toHaveBeenNthCalledWith(1, "original", "worker-7", 0);
  const field = input();
  update(batch("new", first, { ...target, path: "/other", branch: "new-branch" }), run);
  await expect
    .element(child(target.id))
    .toHaveAccessibleDescription("OpenCode · build-host · new-branch · sample/coder · running");
  expect(terminal.element().textContent).toContain("fix/dialog  /work/site");
  agents.report(first, { activity: "working" });
  await expect.element(page.getByRole("heading", { name: "In progress (1)" })).toBeVisible();
  expect(input()).toBe(field);
  field.focus();
  await userEvent.keyboard("y");
  await expect
    .poll(() => vi.mocked(sendWorkerKeys).mock.calls)
    .toEqual([["original", "worker-7", 12, "y"]]);
  vi.mocked(stopOrchestra).mockRejectedValueOnce(new Error("Could not stop this worker."));
  await stop().click();
  await expect.element(page.getByRole("alert")).toHaveTextContent("Could not stop this worker.");
  expect(stopOrchestra).toHaveBeenCalledExactlyOnceWith("original", "worker-7");
  expect(input()).toBe(field);
  await details().click();
  await expect.element(terminal).not.toBeInTheDocument();
  expect(shell.getState().orchestrationOpen).toEqual({ runId: "original", node: 2 });
  expect(open).not.toHaveBeenCalled();
});

function queuedRun(node: OrchestraNode) {
  return batch("queued", first, node);
}

it("marks a live input request on the existing worker row and keeps its terminal open after an answer", async () => {
  const id = "worker-42";
  const target = { ...worker(id), cli: "antigravity", terminal: true, needsInput: true };
  const prompt = "Do you trust the contents of this project?";
  vi.mocked(readWorkerTerminal).mockImplementation(async (_run, _id, offset) => ({
    generation: 7,
    offset: prompt.length,
    data: offset ? "" : btoa(prompt),
    reset: false,
    live: true,
    cols: 100,
    rows: 28,
  }));
  await show([batch("trust", first, target)]);
  const row = child(id);
  const hint = "Antigravity · This computer · fix/dialog · sample/coder · ";
  await expect.element(row).toHaveAccessibleDescription(hint + "Needs input");
  await expect.element(row).toHaveAttribute("data-tip", hint + "Needs input");
  expect(row.element().querySelector(".text-status-attention")).not.toBeNull();
  expect(row.element().closest("li")!.querySelectorAll("button")).toHaveLength(1);
  await row.click();
  const status = dialog(id).getByText("Needs input", { exact: true });
  await expect.element(status).toBeVisible();
  await expect.element(stop()).toBeVisible();
  await expect.poll(() => rows()?.replaceAll("\u00a0", " ")).toContain(prompt);
  const field = input();
  await expect.poll(() => field.readOnly).toBe(false);
  field.focus();
  await userEvent.keyboard("y");
  await expect.poll(() => vi.mocked(sendWorkerKeys).mock.calls).toEqual([["trust", id, 7, "y"]]);
  update(batch("trust", first, { ...target, needsInput: false }));
  await expect.element(row).toHaveAccessibleDescription(hint + "running");
  expect(row.element().querySelector(".text-status-attention")).toBeNull();
  await expect.element(dialog(id).getByText("Running", { exact: true })).toBeVisible();
  await expect.element(status).not.toBeInTheDocument();
  expect(input()).toBe(field);
  await hide().click();
  await expect.element(row).toHaveFocus();
  expect(stopOrchestra).not.toHaveBeenCalled();
});

it("waits for an attached terminal, keeps it through auto-fold and reopens read-only history", async () => {
  const id = "worker-9";
  await show([queuedRun(worker(id, "queued"))]);
  await child(id).click();
  await expect
    .element(dialog(id).getByText("Waiting for a free worker slot.", { exact: true }))
    .toBeVisible();
  await expect.element(stop()).toBeVisible();
  expect(remove().elements()).toHaveLength(0);
  const queueReason = "Waiting for memory to become available.";
  update(queuedRun({ ...worker(id, "queued"), queueReason }));
  await expect.element(dialog(id).getByText(queueReason, { exact: true })).toBeVisible();
  expect(dialog(id).getByText("Waiting for a free worker slot.").elements()).toHaveLength(0);
  update(queuedRun(worker(id)));
  await expect.element(noTerminal(id)).toBeVisible();
  expect(readWorkerTerminal).not.toHaveBeenCalled();
  let output = "Live";
  vi.mocked(readWorkerTerminal).mockImplementation(async (_run, _id, offset) => ({
    generation: 1,
    offset: output.length,
    data: btoa(output.slice(offset)),
    reset: false,
    live: output === "Live",
    cols: 100,
    rows: 28,
  }));
  const attached = { ...worker(id), terminal: true };
  update(queuedRun(attached));
  await expect.poll(rows).toContain("Live");
  const field = input();
  await stop().click();
  expect(stopOrchestra).toHaveBeenCalledExactlyOnceWith("queued", id);
  output += "Done";
  update(queuedRun({ ...attached, phase: "stopped" }));
  await expect.element(parents().nth(0)).toHaveAttribute("aria-expanded", "false");
  await expect.element(child(id)).not.toBeInTheDocument();
  await expect.poll(rows).toContain("LiveDone");
  expect(input()).toBe(field);
  expect(field.readOnly).toBe(true);
  expect(stop().elements()).toHaveLength(0);
  field.focus();
  await userEvent.keyboard("x");
  expect(sendWorkerKeys).not.toHaveBeenCalled();
  await hide().click();
  await expect.element(parents().nth(0)).toHaveFocus();
  await parents().nth(0).click();
  await child(id).click();
  await expect.poll(rows).toContain("LiveDone");
  await expect
    .element(dialog(id).getByText("Read-only terminal history", { exact: true }))
    .toBeVisible();
  expect(input().readOnly).toBe(true);
  await userEvent.keyboard("{Escape}");
  await expect.element(dialog(id)).not.toBeInTheDocument();
  expect(stopOrchestra).toHaveBeenCalledTimes(1);
});

it("survives a dismissed list and closes when its run disappears even if another has the same worker ID", async () => {
  const id = "worker-3";
  const { view } = await show([batch("old", first, worker(id, "queued"))]);
  await child(id).click();
  await expect.element(dialog(id)).toBeVisible();
  await view.unmount();
  update(batch("new", first, { ...worker(id), terminal: true }));
  await expect.element(dialog(id)).not.toBeInTheDocument();
  expect(details().elements()).toHaveLength(0);
  expect(stop().elements()).toHaveLength(0);
  expect(readWorkerTerminal).not.toHaveBeenCalled();
  const count = vi.mocked(listOrchestras).mock.calls.length;
  update();
  expect(listOrchestras).toHaveBeenCalledTimes(count);
});

it("only deletes after the whole run settles and keeps the viewer open on failure", async () => {
  const target = { ...worker("worker-42", "completed"), output: "Review complete." };
  const other = worker("worker-43");
  const run = batch("original", first, target, other);
  await show([run]);
  const parent = parents().nth(0);
  await child(target.id).click();
  await expect.element(dialog(target.id).getByText(target.output)).toBeVisible();
  expect(remove().elements()).toHaveLength(0);
  expect(stop().elements()).toHaveLength(0);
  expect(readWorkerTerminal).not.toHaveBeenCalled();
  const remaining = worker(other.id, "stopped");
  const done = { ...run, parent: worker("lead", "completed"), workers: [target, remaining] };
  update(done);
  await expect.element(remove()).toBeVisible();
  vi.mocked(deleteOrchestraWorker).mockRejectedValueOnce(
    new Error("Could not delete this worker."),
  );
  await remove().click();
  await expect
    .element(dialog(target.id).getByRole("alert"))
    .toHaveTextContent("Could not delete this worker.");
  expect(deleteOrchestraWorker).toHaveBeenCalledExactlyOnceWith("original", target.id);
  vi.mocked(listOrchestras).mockResolvedValue([{ ...done, workers: [remaining] }]);
  await remove().click();
  await expect.element(dialog(target.id)).not.toBeInTheDocument();
  expect(deleteOrchestraWorker).toHaveBeenCalledTimes(2);
  expect(stopOrchestra).not.toHaveBeenCalled();
  await expect.element(parent).toHaveFocus();
  await parent.click();
  await expect.element(child(remaining.id)).toBeVisible();
  expect(child(target.id).elements()).toHaveLength(0);
  await child(remaining.id).click();
  vi.mocked(listOrchestras).mockResolvedValue([]);
  await remove().click();
  await expect.element(dialog(remaining.id)).not.toBeInTheDocument();
  expect(deleteOrchestraWorker).toHaveBeenLastCalledWith("original", remaining.id);
  await expect.element(parent).not.toHaveAttribute("aria-expanded");
  await expect.element(parent).toHaveFocus();
});

it("closes an externally deleted worker without opening the next worker or losing its parent", async () => {
  const target = worker("worker-16", "failed");
  const other = worker("worker-17", "completed");
  const run = { ...batch("stable", first, target, other), parent: worker("lead", "completed") };
  await show([run]);
  const parent = parents().nth(0);
  await expect.element(parent).toHaveAttribute("aria-expanded", "false");
  await parent.click();
  await child(target.id).click();
  await expect.element(remove()).toBeVisible();
  vi.mocked(listOrchestras).mockRejectedValueOnce(new Error("Temporary list error."));
  const reads = vi.mocked(listOrchestras).mock.calls.length;
  window.dispatchEvent(new Event("tauminus-runs-changed"));
  await expect.poll(() => vi.mocked(listOrchestras).mock.calls.length).toBe(reads + 1);
  await expect.element(dialog(target.id)).toBeVisible();
  update({ ...run, workers: [other] });
  await expect.element(dialog(target.id)).not.toBeInTheDocument();
  await expect.element(child(other.id)).toBeVisible();
  await expect.element(parent).toHaveFocus();
  expect(deleteOrchestraWorker).not.toHaveBeenCalled();
  await child(other.id).click();
  await expect.element(dialog(other.id)).toBeVisible();
});
