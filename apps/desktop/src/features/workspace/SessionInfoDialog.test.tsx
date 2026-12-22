// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Workbench } from "@/app/workbench.ts";
import { fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";

import { SessionInfoDialog } from "./SessionInfoDialog.tsx";

const shells: Workbench[] = [];

beforeEach(() => {
  fakeAgents.reset();
});

afterEach(() => {
  for (const shell of shells.splice(0)) shell.dispose();
  sessionStorage.clear();
});

async function setupShell(kind: "manual" | "assignSession" = "manual") {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "web", address: "web.test", tags: [] });
  const saved = (await hosts.list()).hosts.find((h) => h.label === "web");
  if (!saved) throw new Error("missing saved host");
  const row = { id: "project-1", host: saved.id, path: "/srv/api", name: "api", origin: { kind } };
  sessionStorage.setItem("e2e.tauminus.projects", JSON.stringify({ projects: [row], next: 2 }));
  const projects = fakeProjects({
    storage: sessionStorage,
    home: "/home/me",
    folders: [
      { host: null, path: "/home/me" },
      { host: saved.id, path: "/srv/api" },
    ],
    hosts: () => [saved.id],
  });
  const shell = new Workbench({
    sessions: fakeSessionsOver(projects),
    agentSessions: fakeAgents,
    hosts,
    projects,
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(shell);
  await shell.hosts.load();
  await shell.projects.load();
  const all = shell.projects.getSnapshot().projects;
  const home = all.find((p) => p.id === "home")!;
  const api = all.find((p) => p.name === "api")!;
  return { shell, saved, home, api };
}

describe("SessionInfoDialog", () => {
  it("reports Unknown after rediscovery without launch metadata", async () => {
    const { shell, saved } = await setupShell();
    const request = {
      cli: "codex",
      hostId: saved.id,
      args: [],
      folder: null,
      executable: null,
      projectId: null,
    };
    expect(shell.tabs.openPlainAgent(request, "Codex", "web").ok).toBe(true);
    const tab = shell.workspace.activeTab!;
    const terminal = shell.workspace.terminal(tab.focused)!;
    const surface = document.createElement("div");
    document.body.append(surface);
    try {
      terminal.attach(surface);
      await render(<SessionInfoDialog shell={shell} tab={tab} />);
      const mode = page.getByRole("group", { name: "Agent mode" });
      await expect.element(mode.getByText("Normal", { exact: true })).toBeVisible();
      const spec = terminal.spec;
      if (spec.kind !== "plain-agent" || !spec.key) throw new Error("missing launch key");
      fakeAgents.detach(spec.key);
      await expect.element(mode.getByText("Normal", { exact: true })).toBeVisible();
      fakeAgents.remove(spec.key);
      fakeAgents.restore(spec.key, "codex");
      await expect.element(mode.getByText("Unknown", { exact: true })).toBeVisible();
    } finally {
      surface.remove();
    }
  });

  it("uses the tab name for a plain local terminal and closes via the footer and Escape", async () => {
    const { shell, home } = await setupShell();
    expect(shell.tabs.newTerminalIn(home).ok).toBe(true);
    const tab = shell.workspace.activeTab!;
    shell.workspace.renameTab(tab.id, "Local work");
    const onClose = vi.fn<() => void>();

    await render(<SessionInfoDialog shell={shell} tab={tab} onClose={onClose} />);
    const dialog = page.getByRole("dialog", { name: "Local work", exact: true });
    await expect.element(dialog).toBeVisible();
    expect(dialog.getByRole("group", { name: "Agent mode" }).elements()).toHaveLength(0);
    await expect.element(dialog.getByRole("heading", { name: "Local work" })).toBeVisible();
    const close = dialog.getByRole("button", { name: "Close", exact: true }).last();
    await expect.element(close).toHaveClass(/tm-btn-secondary/u);
    await expect.element(close).toHaveFocus();
    await expect.element(dialog.getByText("This computer", { exact: true })).toBeVisible();
    await expect.element(dialog.getByText("Home (/home/me)")).toBeVisible();
    await expect.element(dialog.getByText("Added manually")).toBeVisible();
    await expect.element(dialog.getByText("Plain local terminal", { exact: true })).toBeVisible();
    await expect.element(dialog.getByText("Ends with its process")).toBeVisible();
    await expect.element(dialog.getByText("Working directory: Not reported")).toBeVisible();
    await expect.element(dialog.getByText("Unaffected")).toBeVisible();

    await userEvent.keyboard("{Escape}");
    expect(onClose).toHaveBeenCalledTimes(1);

    await close.click();
    expect(onClose).toHaveBeenCalledTimes(2);
  });

  it("reports an observed launch and follows changes to the agent's mode and attachment", async () => {
    const { shell, saved } = await setupShell();
    shell.agentSessions!.start();
    const request = {
      cli: "codex",
      hostId: saved.id,
      args: [],
      folder: null,
      executable: null,
      projectId: null,
    };
    expect(shell.tabs.openPlainAgent(request, "Codex", "web").ok).toBe(true);
    const tab = shell.workspace.activeTab!;
    const terminal = shell.workspace.terminal(tab.focused)!;
    const surface = document.createElement("div");
    document.body.append(surface);
    try {
      terminal.attach(surface);
      await render(<SessionInfoDialog shell={shell} tab={tab} />);
      const mode = page.getByRole("group", { name: "Agent mode" });
      await expect.element(mode.getByText("Normal", { exact: true })).toBeVisible();
      const spec = terminal.spec;
      if (spec.kind !== "plain-agent" || !spec.key) throw new Error("missing launch key");

      // Tagging the host prod changes nothing about the agent's mode.
      await shell.hosts.saveHost({
        id: saved.id,
        label: "web",
        address: "web.test",
        tags: ["prod"],
      });
      await expect.element(mode.getByText("Normal", { exact: true })).toBeVisible();
      await expect.element(mode.getByRole("radio")).not.toBeInTheDocument();
      fakeAgents.detach(spec.key);
      await expect.element(mode.getByText("Normal", { exact: true })).toBeVisible();
      fakeAgents.remove(spec.key);
      fakeAgents.restore(spec.key, "codex");
      await expect.element(mode.getByText("Unknown", { exact: true })).toBeVisible();
      fakeAgents.report(spec.key, { launchMode: "normal", attached: true });
      await expect.element(mode.getByText("Normal", { exact: true })).toBeVisible();
    } finally {
      surface.remove();
    }
  });

  it.each(["manual", "assignSession"] as const)(
    "shows plain SSH details, connection lifecycle and a project of origin %s as added manually",
    async (origin) => {
      const { shell, api } = await setupShell(origin);
      expect(shell.tabs.newTerminalIn(api).ok).toBe(true);
      const tab = shell.workspace.activeTab!;

      await render(<SessionInfoDialog shell={shell} tab={tab} onClose={() => {}} />);
      const dialog = page.getByRole("dialog", { name: "web", exact: true });
      await expect.element(dialog.getByRole("heading", { name: "web", exact: true })).toBeVisible();
      await expect
        .element(dialog.getByRole("definition").filter({ hasText: /^web$/u }))
        .toBeVisible();
      await expect.element(dialog.getByText("api (/srv/api)")).toBeVisible();
      await expect.element(dialog.getByText("Added manually")).toBeVisible();
      await expect.element(dialog.getByText("Plain SSH", { exact: true })).toBeVisible();
      await expect.element(dialog.getByText("Ends with its connection")).toBeVisible();
      await expect
        .element(dialog.getByText("Connection lost; remote process unverified"))
        .toBeVisible();
      await expect
        .element(dialog.getByText("Connection closed; remote process unverified"))
        .toBeVisible();
    },
  );
});
