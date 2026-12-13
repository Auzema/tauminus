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
import {
  checkCliModel,
  checkOpenCodeProvider,
  inspectCli,
  type CliInfo,
} from "@/ipc/cli-catalog.ts";
import Orchestration from "./Orchestration.tsx";
import { RunTree } from "./RunTree.tsx";
import { guideKey, rolesKey } from "./plan.ts";

vi.mock("@/ipc/orchestra.ts", () => ({
  listOrchestras: vi.fn<typeof listOrchestras>(),
  startOrchestra: vi.fn<typeof startOrchestra>(),
  stopOrchestra: vi.fn<typeof stopOrchestra>(),
  sendOrchestra: vi.fn<typeof sendOrchestra>(),
}));
vi.mock("@/ipc/cli-catalog.ts", () => ({
  checkCliModel: vi.fn<typeof checkCliModel>(),
  checkOpenCodeProvider: vi.fn<typeof checkOpenCodeProvider>(),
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
const endpointKey = (host: string | null) =>
  "tauminus.orchestration.opencode.v1." + JSON.stringify(host);
afterEach(() => {
  shell?.dispose();
  sessionStorage.removeItem(guideKey);
  sessionStorage.removeItem(rolesKey);
  for (const key of Object.keys(sessionStorage))
    if (key.startsWith("tauminus.orchestration.opencode.v1.")) sessionStorage.removeItem(key);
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
  await expect.poll(() => guide.element().textContent).toContain("connected SSH host");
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
  const saved = vi.fn<() => string | null>(() => sessionStorage.getItem(rolesKey));
  window.addEventListener("tauminus-roles-changed", saved, { once: true });
  await pick("Role for Codex", "Worker");
  expect(saved.mock.results[0]?.value).toContain('"role":"worker"');
  await userEvent.click(page.getByRole("switch", { name: "Enable OpenCode" }));
  await click("Details for Codex");
  expect(inspectCli).toHaveBeenCalledExactlyOnceWith(null, "codex");
  await expect.element(page.getByText("24 of 100")).toBeVisible();
  await expect.element(page.getByText("demo@example.com")).toBeVisible();
  expect(region("Codex details").element().textContent).not.toContain("Balance");
  expect(page.getByText("Not reported").elements()).toHaveLength(0);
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

const openCodeInfo: CliInfo = {
  signedIn: "unknown",
  account: null,
  plan: null,
  usage: "$2 in 30 days",
  balance: null,
  models: ["router/vendor/code", "router/chat", "second/alpha", "invalid"],
  note: "OpenCode lists provider/model IDs.",
  canCheck: true,
};

async function addProvider(id: string, baseUrl: string) {
  await click("Add provider");
  await userEvent.fill(field("Provider ID"), id);
  await userEvent.fill(field("Base URL"), baseUrl);
  await click("Save provider");
}

it("uses the same details in Team, drops stale inspections and omits absent Antigravity account fields", async () => {
  await setup({ scan: true });
  let resolveStale!: (info: CliInfo) => void;
  const stale = new Promise<CliInfo>((resolve) => {
    resolveStale = resolve;
  });
  vi.mocked(inspectCli)
    .mockReturnValueOnce(stale)
    .mockRejectedValueOnce(new Error("CLI unavailable."))
    .mockResolvedValue({
      ...openCodeInfo,
      signedIn: "signedIn",
      account: "  ",
      usage: "Gemini 80% remaining",
      models: ["gemini-pro"],
      note: "The CLI reports quota for the active login.",
    });
  await pick("CLI", "Antigravity");
  expect(inspectCli).not.toHaveBeenCalled();
  await click("Details for Antigravity");
  expect(inspectCli).toHaveBeenCalledExactlyOnceWith(null, "agy");
  await click("Details for Antigravity");
  await click("Details for Antigravity");
  await expect.element(page.getByText("CLI unavailable.")).toBeVisible();
  await click("Refresh details");
  const panel = region("Antigravity details");
  await expect.element(page.getByText("Gemini 80% remaining")).toBeVisible();
  resolveStale({ ...openCodeInfo, account: "stale@example.com" });
  await pick("Reported models", "gemini-pro");
  await expect.element(field("Model")).toHaveValue("gemini-pro");
  expect(panel.element().textContent).toContain("Signed in");
  expect(panel.element().textContent).not.toMatch(/Account|Balance|Plan|stale@example.com/u);
  expect(checkCliModel).not.toHaveBeenCalled();
  expect(checkOpenCodeProvider).not.toHaveBeenCalled();
});

it("groups installed OpenCode models by the first slash and chooses the full model for Team", async () => {
  await setup({ scan: true });
  vi.mocked(inspectCli).mockResolvedValue(openCodeInfo);
  vi.mocked(checkCliModel).mockResolvedValue({ status: "available", note: "Listed only." });
  await click(/^Worker 1 /u);
  await pick("CLI", "OpenCode");
  expect(inspectCli).not.toHaveBeenCalled();
  await click("Details for OpenCode");
  expect(inspectCli).toHaveBeenCalledExactlyOnceWith(null, "opencode");
  await expect.element(region("router in OpenCode")).toBeVisible();
  await expect.element(region("second in OpenCode")).toBeVisible();
  expect(region("invalid in OpenCode").elements()).toHaveLength(0);
  await pick("Provider", "router");
  expect(region("second in OpenCode").elements()).toHaveLength(0);
  await click("Reported models");
  expect(
    page
      .getByRole("option")
      .elements()
      .map((item) => item.textContent),
  ).toEqual(["vendor/code", "chat"]);
  await userEvent.click(page.getByRole("option", { name: "vendor/code" }));
  await expect.element(field("Provider/model")).toHaveValue("router/vendor/code");
  await pick("Provider", "second");
  await expect.element(field("Provider/model")).toHaveValue("router/vendor/code");
  await pick("Reported models", "alpha");
  await expect.element(field("Provider/model")).toHaveValue("second/alpha");
  await click("Check catalog");
  expect(checkCliModel).toHaveBeenCalledExactlyOnceWith(null, "opencode", "second/alpha", false);
  expect(checkOpenCodeProvider).not.toHaveBeenCalled();
  expect(startOrchestra).not.toHaveBeenCalled();
});

it("saves endpoint metadata per host and keeps test requests and keys out of OpenCode launches", async () => {
  await setup({ scan: true });
  vi.mocked(inspectCli).mockResolvedValue(openCodeInfo);
  vi.mocked(checkOpenCodeProvider)
    .mockResolvedValueOnce({
      status: "available",
      models: ["vendor/model", "alt"],
      note: "Catalog only.",
    })
    .mockResolvedValueOnce({ status: "limited", models: [], note: "Quota reached." });
  const baseUrl = "https://router.example.test/api/v1";
  const apiKey = "test-only";
  await pick("CLI", "Codex");
  await userEvent.fill(field("Team task"), "Review changes");
  await click("CLIs & accounts");
  await click("Details for OpenCode");
  await addProvider("router", baseUrl);
  await addProvider("local", "http://localhost:8080/v1");
  await expect.element(region("local endpoint")).toBeVisible();
  await click("Edit local");
  await userEvent.fill(field("Base URL"), "http://127.0.0.1:9000/v1");
  await click("Save provider");
  await expect.element(page.getByText("http://127.0.0.1:9000/v1")).toBeVisible();
  await click("Remove local");
  expect(region("local endpoint").elements()).toHaveLength(0);
  const key = page.getByLabelText("API key (optional)");
  await userEvent.fill(key, apiKey);
  expect(checkOpenCodeProvider).not.toHaveBeenCalled();
  await click("Test API");
  expect(checkOpenCodeProvider).toHaveBeenCalledExactlyOnceWith({ baseUrl, apiKey });
  await pick("API models", "vendor/model");
  await expect.element(field("Model ID")).toHaveValue("vendor/model");
  expect(region("router endpoint").element().textContent).toContain("may cost money");
  expect(checkOpenCodeProvider).toHaveBeenCalledOnce();
  await click("Test model");
  await expect.element(page.getByText(/Quota reached/u)).toBeVisible();
  expect(checkOpenCodeProvider).toHaveBeenLastCalledWith({
    baseUrl,
    apiKey,
    model: "vendor/model",
  });
  await click("Use model");
  await expect.element(field("Model to check")).toHaveValue("router/vendor/model");
  await click("Team");
  await click(/^Worker 1 /u);
  await pick("CLI", "OpenCode");
  await click("Details for OpenCode");
  await expect.element(key).toHaveValue("");
  expect(button("API models").elements()).toHaveLength(0);
  expect(sessionStorage.getItem(endpointKey(null))).toEqual(
    JSON.stringify([{ id: "router", baseUrl }]),
  );
  expect(JSON.stringify(sessionStorage)).not.toContain(apiKey);
  await userEvent.fill(field("Model ID"), "vendor/model");
  await click("Use model");
  await expect.element(field("Provider/model")).toHaveValue("router/vendor/model");
  expect(checkOpenCodeProvider).toHaveBeenCalledTimes(2);
  expect(checkCliModel).not.toHaveBeenCalled();
  await click("Review team");
  await click("Start run");
  const plan = vi.mocked(startOrchestra).mock.calls[0]![0];
  expect(plan.workers[0]?.model).toBe("router/vendor/model");
  expect(JSON.stringify(plan)).not.toContain(baseUrl);
  expect(JSON.stringify(plan)).not.toContain(apiKey);
});

it("rejects credential-bearing URLs, checks endpoint IDs and keeps local cards independent on narrow screens", async () => {
  const viewport = { width: window.innerWidth, height: window.innerHeight };
  await page.viewport(390, 740);
  try {
    await setup({ scan: true });
    vi.mocked(inspectCli).mockResolvedValue({ ...openCodeInfo, models: [] });
    vi.mocked(checkOpenCodeProvider).mockResolvedValue({
      status: "unknown",
      note: "No models returned.",
      models: [],
    });
    await click("CLIs & accounts");
    await click("Details for OpenCode");
    await click("Add provider");
    await userEvent.fill(field("Provider ID"), "custom");
    await userEvent.fill(field("Base URL"), "https://user:private@example.test/v1");
    await expect.element(button("Save provider")).toHaveAttribute("aria-disabled", "true");
    await userEvent.fill(field("Base URL"), "https://api.example.test/v1?api_key=private");
    await expect.element(button("Save provider")).toHaveAttribute("aria-disabled", "true");
    await userEvent.fill(field("Base URL"), "http://api.example.test/v1");
    await expect.element(button("Save provider")).toHaveAttribute("aria-disabled", "true");
    expect(sessionStorage.getItem(endpointKey(null))).toBeNull();
    await userEvent.fill(field("Base URL"), "https://api.example.test/v1");
    await click("Save provider");
    const card = region("custom endpoint");
    await userEvent.fill(card.getByLabelText("API key (optional)"), "test-only");
    await click("Add provider");
    await userEvent.fill(field("Provider ID"), "CUSTOM");
    await userEvent.fill(field("Base URL"), "http://localhost:8888/v1");
    await expect.element(button("Save provider")).toHaveAttribute("aria-disabled", "true");
    await userEvent.fill(field("Provider ID"), "local");
    await click("Save provider");
    expect(sessionStorage.getItem(endpointKey(null))).not.toContain("test-only");
    const local = region("local endpoint");
    await expect.element(local.getByLabelText("API key (optional)")).toHaveValue("");
    await userEvent.click(local.getByRole("button", { name: "Test API" }));
    expect(checkOpenCodeProvider).toHaveBeenCalledExactlyOnceWith({
      baseUrl: "http://localhost:8888/v1",
    });
    await expect.element(local.getByText(/No models returned/u)).toBeVisible();
    await expect
      .element(local.getByRole("button", { name: "Test model" }))
      .toHaveAttribute("aria-disabled", "true");
    const details = region("OpenCode details").element();
    expect(details.scrollWidth).toBeLessThanOrEqual(details.clientWidth);
    await click("Edit custom");
    await userEvent.fill(field("Base URL"), "https://new.example.test/v1");
    await click("Save provider");
    await expect.element(card.getByLabelText("API key (optional)")).toHaveValue("");
    await expect.element(local.getByText(/No models returned/u)).toBeVisible();
    expect(checkOpenCodeProvider).toHaveBeenCalledOnce();
  } finally {
    await page.viewport(viewport.width, viewport.height);
  }
});

it("does not infer Codex sign-in from models or notify other views of a failed role save", async () => {
  await setup({ scan: true });
  vi.mocked(inspectCli).mockResolvedValue({
    ...openCodeInfo,
    models: ["gpt-5"],
    usage: null,
    note: "",
  });
  await click("CLIs & accounts");
  await click("Details for Codex");
  const panel = region("Codex details");
  await expect.element(panel.getByText(/did not report a sign-in status/u)).toBeVisible();
  expect(panel.element().querySelector("dl")).toBeNull();
  expect(panel.element().textContent).not.toMatch(/Signed in|Signed out|Not reported/u);
  const listener = vi.fn<() => void>();
  window.addEventListener("tauminus-roles-changed", listener);
  try {
    using write = vi.spyOn(Storage.prototype, "setItem").mockImplementationOnce(() => {
      throw new Error("Storage unavailable");
    });
    await pick("Role for Codex", "Worker");
    await expect.element(page.getByText(/Could not save role choices/u)).toBeVisible();
    expect(write).toHaveBeenCalled();
    expect(listener).not.toHaveBeenCalled();
    expect(sessionStorage.getItem(rolesKey)).toBeNull();
  } finally {
    window.removeEventListener("tauminus-roles-changed", listener);
  }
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
  vi.mocked(inspectCli).mockResolvedValue(openCodeInfo);
  await click("Details for OpenCode");
  expect(inspectCli).toHaveBeenCalledExactlyOnceWith(remote, "opencode");
  await addProvider("remote", "https://remote.example.test/v1");
  expect(sessionStorage.getItem(endpointKey(remote))).toContain("remote.example.test");
  expect(sessionStorage.getItem(endpointKey(null))).toBeNull();
  expect(button("Test API").elements()).toHaveLength(0);
  expect(button("Test model").elements()).toHaveLength(0);
  expect(page.getByLabelText("API key (optional)").elements()).toHaveLength(0);
  expect(checkOpenCodeProvider).not.toHaveBeenCalled();
  await click("Details for OpenCode");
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

it("opens the selected worker's results from a collapsed sidebar without starting a new job", async () => {
  const { view, project, close } = await setup({ scan: true });
  await view.unmount();
  const member = {
    cli: "codex",
    projectId: project.id,
    hostId: null,
    model: "",
    fallbackModels: [],
  };
  const batch = runFor({
    prompt: "Review branch",
    parent: member,
    workers: [{ ...member, cli: "opencode", model: "sample/coder", worktree: true }],
  });
  vi.mocked(listOrchestras).mockResolvedValue([batch]);
  const tree = await render(<RunTree shell={shell} />);
  await userEvent.click(page.getByText(/Codex · 1 worker · running/u));
  await userEvent.click(button(/OpenCode · running/u));
  const selected = shell.getState().orchestrationOpen;
  expect(selected).toEqual({ runId: batch.id, node: 1 });
  if (!selected || typeof selected !== "object") throw new Error("No selected run");
  await tree.unmount();
  await render(
    <Orchestration shell={shell} project={project} selection={selected} onClose={close} />,
  );
  await expect.poll(() => region("Agent results").element().textContent).toContain("sample/coder");
  expect(startOrchestra).not.toHaveBeenCalled();
  expect(inspectCli).not.toHaveBeenCalled();
});
