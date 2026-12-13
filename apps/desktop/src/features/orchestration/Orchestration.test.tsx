// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { FakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import {
  listOrchestras,
  sendOrchestra,
  startOrchestra,
  stopOrchestra,
  type OrchestraNode,
  type OrchestraPlan,
  type OrchestraRun,
  type OrchestraTarget,
} from "@/ipc/orchestra.ts";
import { checkCliModel, inspectCli } from "@/ipc/cli-catalog.ts";
import Orchestration from "./Orchestration.tsx";
import { guideKey, rolesKey } from "./plan.ts";

vi.mock("@/ipc/orchestra.ts", () => ({
  listOrchestras: vi.fn<typeof listOrchestras>(),
  startOrchestra: vi.fn<typeof startOrchestra>(),
  stopOrchestra: vi.fn<typeof stopOrchestra>(),
  sendOrchestra: vi.fn<typeof sendOrchestra>(),
}));
vi.mock("@/ipc/cli-catalog.ts", () => ({
  checkCliModel: vi.fn<typeof checkCliModel>(),
  inspectCli: vi.fn<typeof inspectCli>(),
}));

const button = (name: string | RegExp) =>
  page.getByRole("button", { name, exact: typeof name === "string" });
const field = (name: string) => page.getByRole("textbox", { name, exact: true });
const check = (name: string | RegExp) => page.getByRole("checkbox", { name });
const region = (name: string) => page.getByRole("region", { name, exact: true });
const click = async (name: string | RegExp) => userEvent.click(button(name));
async function pick(name: string, value: string) {
  await click(name);
  await userEvent.click(page.getByRole("option", { name: value, exact: true }));
}

let shell: Workbench;
afterEach(() => {
  shell?.dispose();
  sessionStorage.removeItem(guideKey);
  sessionStorage.removeItem(rolesKey);
  vi.resetAllMocks();
});

const node = (target: OrchestraTarget, id: string): OrchestraNode => ({
  ...target,
  id,
  phase: "running",
  output: "",
  error: "",
  events: [],
  startedMs: 1700000000000,
  path: target.worktree ? "/work/review" : "/work/app",
  branch: target.worktree ? "review" : "main",
  diff: "",
});
function runFor(plan: OrchestraPlan): OrchestraRun {
  return {
    id: "batch",
    prompt: plan.prompt,
    parent: node(plan.parent, "lead"),
    workers: plan.workers.map((target, i) => node(target, "w" + i)),
  };
}

async function setup(options: { guide?: boolean; scan?: boolean } = {}) {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "Build", address: "build.test", tags: [] });
  const remote = hosts.ids()[0]!;
  const projects = fakeProjects({
    hosts: () => hosts.ids(),
    folders: [
      { host: null, path: "/work/app" },
      { host: remote, path: "/srv/site" },
    ],
  });
  const agents = new FakeAgents();
  const preflight = new FakeInventory();
  if (options.scan) await preflight.run(null);
  const scan = vi.spyOn(preflight, "run");
  if (!options.guide) sessionStorage.setItem(guideKey, "seen");
  shell = new Workbench({
    sessions: fakeSessions,
    projects,
    hosts,
    agents: async () => agents,
    preflight,
    vault: fakeVault(),
    userAgent: "test",
    storage: sessionStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  await shell.hosts.load();
  await shell.projects.load();
  const { added: project } = await shell.projects.add({
    host: null,
    path: "/work/app",
    name: "app",
  });
  const { added: site } = await shell.projects.add({
    host: remote,
    path: "/srv/site",
    name: "site",
  });
  let current: OrchestraRun | undefined;
  vi.mocked(listOrchestras).mockImplementation(async () => (current ? [current] : []));
  vi.mocked(startOrchestra).mockImplementation(async (plan) => {
    current = runFor(plan);
    return current;
  });
  const close = vi.fn<() => void>();
  const view = await render(<Orchestration shell={shell} project={project} onClose={close} />);
  return { agents, scan, close, view, project, site, remote };
}

it("guides a first visit, preserves a draft on replay and never scans or launches during the tour", async () => {
  const { scan, view, project, close } = await setup({ guide: true });
  const guide = region("Orchestration guide");
  await expect.poll(() => guide.element().textContent).toContain("Highlights and triggers");
  await click("Skip");
  await userEvent.fill(field("Team task"), "Check the release notes");
  await click("Guide");
  await click("Next");
  await expect.element(region("CLIs and accounts")).toBeVisible();
  await click("Next");
  await expect.element(field("Team task")).toHaveValue("Check the release notes");
  await click("Next");
  await expect.element(region("Worker 1 setup")).toBeVisible();
  await click("Next");
  await expect.element(page.getByText("No runs yet")).toBeVisible();
  await click("Finish");
  await expect.element(field("Team task")).toHaveValue("Check the release notes");
  await click("Close");
  await click("Keep editing");
  expect(close).not.toHaveBeenCalled();
  await view.unmount();
  await render(<Orchestration shell={shell} project={project} onClose={close} />);
  expect(guide.elements()).toHaveLength(0);
  expect(scan).not.toHaveBeenCalled();
  expect(inspectCli).not.toHaveBeenCalled();
  expect(startOrchestra).not.toHaveBeenCalled();
});

it("separates inventory, account, catalog and paid checks and remembers host roles only", async () => {
  const { scan, view, project, close } = await setup();
  vi.mocked(inspectCli).mockResolvedValue({
    signedIn: "signedIn",
    account: "demo@example.com",
    plan: "Demo",
    usage: "24 of 100",
    balance: null,
    models: ["alpha", "beta"],
    note: "Sample models only.",
    canCheck: true,
  });
  vi.mocked(checkCliModel)
    .mockResolvedValueOnce({ status: "available", note: "Listed by this CLI." })
    .mockResolvedValueOnce({ status: "limited", note: "Quota reached." });
  await click("CLIs & accounts");
  expect(scan).not.toHaveBeenCalled();
  await Promise.all(
    ["Claude Code", "Codex", "Antigravity"].map(async (name) => {
      await expect
        .poll(() => button("Role for " + name).element().textContent)
        .toContain("Both roles");
    }),
  );
  await click("Scan CLIs");
  await expect.element(page.getByText("/usr/bin/codex")).toBeVisible();
  expect(scan).toHaveBeenCalledExactlyOnceWith(null);
  expect(inspectCli).not.toHaveBeenCalled();
  await pick("Role for Codex", "Worker");
  await userEvent.click(page.getByRole("switch", { name: "Enable OpenCode" }));
  await click("Account for Codex");
  await click("Inspect account & models");
  await expect.element(page.getByText("24 of 100")).toBeVisible();
  await expect.element(page.getByText("demo@example.com")).toBeVisible();
  await pick("Reported models", "beta");
  await expect.element(field("Model to check")).toHaveValue("beta");
  expect(checkCliModel).not.toHaveBeenCalled();
  await click("Check catalog");
  await expect.element(page.getByText(/Listed by this CLI/u)).toBeVisible();
  expect(checkCliModel).toHaveBeenCalledExactlyOnceWith(null, "codex", "beta", false);
  await click("Send one test request");
  await expect.element(page.getByText(/Quota reached/u)).toBeVisible();
  expect(checkCliModel).toHaveBeenLastCalledWith(null, "codex", "beta", true);
  await view.unmount();
  await render(<Orchestration shell={shell} project={project} onClose={close} />);
  await click("CLIs & accounts");
  await expect.poll(() => button("Role for Codex").element().textContent).toContain("Worker");
  await expect.element(page.getByRole("switch", { name: "Enable OpenCode" })).not.toBeChecked();
  expect(page.getByText("demo@example.com").elements()).toHaveLength(0);
  await pick("Host", "Build (offline)");
  await expect.poll(() => button("Role for Codex").element().textContent).toContain("Both roles");
  await expect.element(button("Scan CLIs")).toHaveAttribute("aria-disabled", "true");
  expect(scan).toHaveBeenCalledOnce();
});

it("keeps local permissions opt-in and removes worker access when the parent drops it", async () => {
  const { agents } = await setup({ scan: true });
  agents.confirmFullAccess = vi
    .fn<(host: string | null) => Promise<boolean>>()
    .mockResolvedValueOnce(false)
    .mockResolvedValueOnce(true);
  await click("CLIs & accounts");
  await click(/Request Full access/u);
  await expect
    .poll(() => region("Local agent launch default").element().textContent)
    .toContain("Supervised");
  await click(/Request Full access/u);
  await expect.element(button("Use Supervised by default")).toBeVisible();
  await click("Team");
  await pick("CLI", "Codex");
  const access = check("Request full local access");
  await expect.element(access).not.toBeChecked();
  await userEvent.click(access);
  await click(/^Worker 1 /u);
  await userEvent.click(access);
  await expect.element(access).toBeChecked();
  await click(/^Parent Codex/u);
  await userEvent.click(access);
  await click(/^Worker 1 /u);
  await expect.element(access).not.toBeChecked();
  await expect.element(access).toHaveAttribute("aria-disabled", "true");
  expect(startOrchestra).not.toHaveBeenCalled();
});

it("reviews a remote worktree and requires fresh approval for an ordered OpenCode quota fallback", async () => {
  const { scan, site, remote } = await setup({ scan: true });
  await pick("CLI", "Antigravity");
  await userEvent.fill(field("Team task"), "Review fixes");
  await click(/^Worker 1 /u);
  await pick("Host", "Build (offline)");
  await expect.element(button("Review team")).toHaveAttribute("aria-disabled", "true");
  shell.setState({
    ...shell.getState(),
    hostLinks: new Map([
      [
        remote,
        {
          kind: "status",
          connection: { kind: "connected" },
          runtime: { kind: "unchecked" },
          freshness: { kind: "neverRead" },
          runtimes: [],
          survivesLogout: "unknown",
          survivesReboot: "unknown",
        },
      ],
    ]),
  });
  await pick("Project", "site");
  await click("Scan CLIs");
  expect(scan).toHaveBeenCalledExactlyOnceWith(remote);
  await pick("CLI", "OpenCode");
  expect(check("Request full local access").elements()).toHaveLength(0);
  await userEvent.fill(field("Worker task"), "Check tests");
  await userEvent.fill(field("OpenCode agent"), "reviewer");
  await userEvent.fill(field("Provider/model"), "a/one");
  await userEvent.click(check("Use a separate Git worktree"));
  await click("Add fallback");
  await userEvent.fill(field("Fallback 1"), "A/two");
  await expect.element(button("Review team")).toHaveAttribute("aria-disabled", "true");
  await expect
    .poll(() => region("Worker 1 setup").element().textContent)
    .toContain("different provider");
  await userEvent.fill(field("Fallback 1"), "b/two");
  await click("Add fallback");
  await userEvent.fill(field("Fallback 2"), "c/three");
  await click("Move fallback 2 up");
  await click("Review team");
  const review = region("Review team");
  await expect.poll(() => review.element().textContent).toContain("a/one → c/three → b/two");
  await expect.poll(() => review.element().textContent).toContain("/srv/site (new worktree)");
  await expect.element(button("Start run")).toHaveAttribute("aria-disabled", "true");
  const consent = check(/Allow the parent/u);
  await userEvent.click(consent);
  await click("Edit team");
  await click("Review team");
  await expect.element(consent).not.toBeChecked();
  await userEvent.click(consent);
  await click("Start run");
  await expect.poll(() => region("Agent results").element().textContent).toContain("Review fixes");
  expect(startOrchestra).toHaveBeenCalledExactlyOnceWith({
    prompt: "Review fixes",
    parent: expect.objectContaining({ cli: "antigravity", hostId: null }),
    workers: [
      {
        cli: "opencode",
        hostId: remote,
        projectId: site.id,
        worktree: true,
        model: "a/one",
        profile: "reviewer",
        fallbackModels: ["c/three", "b/two"],
        task: "Check tests",
      },
    ],
  });
});

it("shows each worker's result and diff, stops only its target, then sends a reviewed follow-up after completion", async () => {
  await setup({ scan: true });
  await pick("CLI", "Codex");
  await userEvent.fill(field("Team task"), "Split the work");
  await click("Add worker");
  await userEvent.fill(field("Worker task"), "Review CSS");
  await userEvent.click(check("Use a separate Git worktree"));
  await click("Review team");
  await click("Start run");
  await click(/^Worker 2 /u);
  await expect.poll(() => region("Agent results").element().textContent).toContain("Review CSS");
  await userEvent.fill(field("Message to Worker 2"), "Explain this");
  await expect.element(button("Send")).toHaveAttribute("aria-disabled", "true");
  const run = runFor(vi.mocked(startOrchestra).mock.calls[0]![0]);
  const stopped = { ...run.workers[1]!, phase: "stopped" as const };
  vi.mocked(listOrchestras).mockResolvedValue([{ ...run, workers: [run.workers[0]!, stopped] }]);
  await click("Stop worker");
  await expect.poll(() => button(/^Worker 2 /u).element().textContent).toContain("Stopped");
  expect(stopOrchestra).toHaveBeenCalledExactlyOnceWith("batch", "w1");
  await expect.poll(() => button(/^Worker 1 /u).element().textContent).toContain("Running");
  vi.mocked(listOrchestras).mockResolvedValue([
    {
      ...run,
      parent: { ...run.parent, phase: "completed", output: "Parent summary" },
      workers: [
        { ...run.workers[0]!, phase: "completed", output: "Styles updated", diff: "-old\n+new" },
        stopped,
      ],
    },
  ]);
  await click("Refresh");
  await click("Compare results");
  await expect
    .poll(() => region("Parent comparison").element().textContent)
    .toContain("Parent summary");
  await expect
    .poll(() => region("Worker 1 comparison").element().textContent)
    .toContain("Styles updated");
  await click("Diff");
  await expect.poll(() => region("Worker 1 comparison").element().textContent).toContain("+new");
  await expect
    .poll(() => region("Worker 2 comparison").element().textContent)
    .toContain("No diff reported");
  await click("Back to agent");
  await expect.element(field("Message to Worker 2")).toHaveValue("Explain this");
  await click("Send");
  expect(sendOrchestra).toHaveBeenCalledExactlyOnceWith("batch", "w1", "Explain this");
  await expect
    .poll(() => region("Agent results").element().textContent)
    .toContain("Message sent to Worker 2.");
  await expect.element(field("Message to Worker 2")).toHaveValue("");
});
