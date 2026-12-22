// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, type Locator, type Page } from "@playwright/test";
import type { Seed, SeedAgentQuestion } from "../../src/ipc/fake-seed.ts";
import { frame } from "../pages/index.ts";

const host = "dev-box";
const project = "project-1";
const folder = "/home/demo/demo";
const fileName = "phone-notes.md";

const agents = [
  { name: "release-review", question: "Use the short release notes?" },
  { name: "docs-review", question: "Publish the documentation draft?" },
] as const;

/** What each launched agent asks, in launch order. */
const questions: SeedAgentQuestion[] = agents.map((agent) => ({
  hostId: host,
  projectId: project,
  cli: "codex",
  name: agent.name,
  text: agent.question,
  keys: [
    ["y", "Use short notes"],
    ["n", "Keep the draft"],
  ],
}));

const seed: Seed = {
  groups: [],
  hosts: [{ id: host, label: host, address: "reconnect.test", settings: { user: "demo" } }],
  projects: [{ host, path: folder, name: "demo" }],
  files: [
    { project, name: fileName, bytes: [...new TextEncoder().encode("Release notes draft.")] },
  ],
  agentQuestions: questions,
};

export const phoneNav = (page: Page) => page.getByRole("navigation", { name: "Workspace views" });
export type Capture = (screen: string) => Promise<void>;

/** Starts Codex on the host twice; each asks its question right away. */
async function launchAgents(page: Page) {
  await page.evaluate(
    async ({ path, id }) => {
      const { fakeInventory }: { fakeInventory: { run(host: string): Promise<unknown> } } =
        await import(path);
      await fakeInventory.run(id);
    },
    { path: "/src/ipc/fake-preflight.ts", id: host },
  );
  for (const { name } of agents) {
    // oxlint-disable-next-line no-await-in-loop -- each launch takes the next question
    await page.getByRole("banner").getByRole("button", { name: "New tab", exact: true }).tap();
    const launcher = page.getByRole("region", { name: "New tab on dev-box" });
    // oxlint-disable-next-line no-await-in-loop -- as above
    await launcher.getByRole("button", { name: /^Codex\b/u }).tap();
    // oxlint-disable-next-line no-await-in-loop -- as above
    await expect(page.getByRole("banner")).toContainText(name);
  }
}

async function newProjectShell(page: Page, capture?: Capture) {
  await page.getByRole("banner").getByRole("button", { name: "New tab", exact: true }).tap();
  const launcher = page.getByRole("region", { name: "New tab on dev-box" });
  const login = launcher.getByRole("button", { name: /^Login shell/u });
  await expect(login).toBeEnabled();
  await capture?.("new-tab");
  await login.tap();
  await expect(page.getByRole("textbox", { name: "Command", exact: true })).toBeEnabled();
}

async function visitMoreDestinations(page: Page, more: Locator, capture?: Capture): Promise<void> {
  await expect(more.getByRole("button", { name: "Session sharing" })).toBeDisabled();
  const visit = async (name: string, file: string) => {
    await more.getByRole("button", { name, exact: true }).tap();
    await expect(page.getByRole("heading", { name, exact: true }).first()).toBeVisible();
    await capture?.(file);
    await page.getByRole("button", { name: "Back to More" }).tap();
    await expect(more).toBeVisible();
  };
  await visit("Changes", "changes");
  await visit("Ports", "ports");
  await visit("Transfers", "transfers");
  await visit("Preview", "preview");
  await more.getByRole("button", { name: "Host tools", exact: true }).tap();
  const hostTools = page.getByRole("dialog", { name: "Host tools" });
  await expect(hostTools.getByRole("heading", { name: "dev-box", exact: true })).toBeVisible();
  await capture?.("host-tools");
  const back = hostTools.getByRole("button", { name: "Back", exact: true });
  await back.tap();
  const sections = hostTools.getByRole("navigation", { name: "Host tools sections" });
  await sections.getByRole("button", { name: "Keys & vaults", exact: true }).tap();
  await expect(hostTools.getByRole("region", { name: "Personal vault" })).toBeVisible();
  await capture?.("keys-and-vaults");
  await back.tap();
  await expect(sections).toBeVisible();
  await hostTools.getByRole("button", { name: "Back to More", exact: true }).tap();
  await expect(hostTools).toHaveCount(0);
  await expect(more).toBeVisible();
  await more.getByRole("button", { name: "Settings", exact: true }).tap();
  const settingsDialog = page.getByRole("dialog", { name: "Settings", exact: true });
  await expect(settingsDialog).toBeVisible();
  await capture?.("settings");
  await settingsDialog.getByRole("button", { name: /^Back(?: to More)?$/u }).tap();
  await expect(settingsDialog).toHaveCount(0);
  await expect(more).toBeVisible();
  await visit("Start", "start");
}

/** Opens the demo project on the in-memory host with its two waiting agents. */
export async function openPhoneDemoProject(page: Page, capture?: Capture) {
  await page.addInitScript((s) => {
    window.tauminusSeed = s;
  }, seed);
  await page.goto("/", { waitUntil: "domcontentloaded" });
  const nav = phoneNav(page);
  const ui = frame(page);
  await expect(nav.getByRole("button")).toHaveCount(4);
  await expect(nav.getByRole("button", { name: "Terminal", exact: true })).toHaveAttribute(
    "aria-current",
    "page",
  );
  const agentTab = nav.getByRole("button", { name: /^Agents/u });

  await nav.getByRole("button", { name: "Hosts" }).tap();
  const card = page.getByRole("region", { name: host, exact: true });
  const projectToggle = card.getByRole("button", { name: /^(Show|Hide) projects on dev-box$/u });
  await expect(projectToggle).toHaveAttribute("aria-expanded", /^(true|false)$/u);
  if ((await projectToggle.getAttribute("aria-expanded")) === "false") await projectToggle.tap();
  const demo = card.getByRole("button", { name: "demo", exact: true });
  await expect(demo).toBeVisible();
  await capture?.("hosts");
  await demo.tap();
  await expect(nav.getByRole("button", { name: "Terminal" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await launchAgents(page);
  await expect(agentTab).toHaveAccessibleName("Agents, 2 need input");
  await newProjectShell(page, capture);
  return { ui, nav, agentTab };
}

export async function runPhoneDemo(page: Page, capture?: Capture): Promise<void> {
  const { ui, nav, agentTab } = await openPhoneDemoProject(page, capture);
  const firstPane = await ui.focusedPane.getAttribute("data-pane-id");
  expect(firstPane).toBeTruthy();
  const keys = page.getByRole("toolbar", { name: "Terminal keys" });
  await keys.getByRole("button", { name: "Ctrl", exact: true }).tap();
  const command = page.getByRole("textbox", { name: "Command", exact: true });
  await command.press("c");
  await expect(ui.focusedScreen).toContainText("^C");
  await command.fill("ls");
  await page.getByRole("button", { name: "Send", exact: true }).tap();
  await expect(ui.focusedScreen).toContainText(fileName);
  await capture?.("terminal");
  await keys.getByRole("button", { name: "Expand input" }).tap();
  await expect(page.getByRole("heading", { name: "Compose", exact: true })).toBeVisible();
  await expect(page.getByRole("textbox", { name: /^demo on dev-box/u })).toBeVisible();
  await capture?.("composer");
  await page.getByRole("button", { name: "Back to Terminal", exact: true }).tap();
  await expect(ui.focusedPane).toHaveAttribute("data-pane-id", firstPane!);
  await newProjectShell(page);
  await expect(ui.focusedPane).not.toHaveAttribute("data-pane-id", firstPane!);
  await page.getByRole("button", { name: "Show 4 tabs" }).tap();
  const sheet = page.getByRole("dialog", { name: "Tabs in demo" });
  const choices = sheet.locator("li > button");
  // The two agents, then the two shells.
  await expect(choices).toHaveCount(4);
  await expect(choices.last()).toHaveAttribute("aria-current", "page");
  await capture?.("tabs-and-panes");
  await choices.nth(2).tap();
  await expect(sheet).toHaveCount(0);
  await expect(ui.focusedPane).toHaveAttribute("data-pane-id", firstPane!);
  await expect(ui.focusedScreen).toContainText(fileName);

  await agentTab.tap();
  const waiting = page.getByRole("region", { name: /^Need attention \(\d+\)$/u });
  const review = waiting.getByRole("button", { name: /^release-review\./u });
  await expect(review).toBeVisible();
  await capture?.("agents");
  await review.tap();
  const answers = page.getByRole("toolbar", { name: "Agent answers" });
  await expect(answers.getByText(agents[0].question, { exact: true })).toBeVisible();
  const yes = answers.getByRole("button", { name: "y Use short notes, answer", exact: true });
  await expect(yes).toBeEnabled();
  await expect(agentTab).toHaveAccessibleName("Agents, 2 need input");
  await capture?.("agent-smart-keys");
  await yes.tap();
  await expect(ui.focusedScreen).toContainText("Answer received: Use short notes");
  await expect(agentTab).toHaveAccessibleName("Agents, 1 needs input");
  await agentTab.tap();
  await expect(waiting.getByRole("button", { name: /^docs-review\./u })).toBeVisible();
  await expect(review).toHaveCount(0);

  await nav.getByRole("button", { name: "More" }).tap();
  const more = page.getByRole("main", { name: "More" });
  await expect(more.getByRole("heading", { name: "demo on dev-box" })).toBeVisible();
  await capture?.("more");
  await visitMoreDestinations(page, more, capture);
  await more.getByRole("button", { name: "Files", exact: true }).tap();
  const inspector = page.getByRole("region", { name: "Project Inspector" });
  const file = inspector.locator('[data-file-path="phone-notes.md"]');
  await expect(file).toBeVisible();
  await capture?.("files");
  await file.tap();
  const editor = page.getByRole("region", { name: "Editor: " + fileName });
  const text = editor.getByRole("textbox", { name: "Edit " + fileName });
  const saved = "Release notes approved on the phone.";
  await expect(text).toHaveText("Release notes draft.");
  await text.fill(saved);
  await expect(editor.getByText(/^Saved \d\d:\d\d$/u)).toBeVisible();
  await capture?.("file-editor");
  const back = page.getByRole("button", { name: "Back to Files", exact: true });
  await back.tap();
  await expect(file).toBeVisible();
  await expect(editor).toHaveCount(0);
  await file.tap();
  await expect(text).toHaveText(saved);
  await back.tap();
  await expect(file).toBeVisible();
}
