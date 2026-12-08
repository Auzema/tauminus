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
import { FakeSessionInventory } from "@/ipc/fake-inventory.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeRuntimeClient, fakeRuntimeControls } from "@/ipc/fake-runtime.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { SessionInventoryClient, SessionInventoryView } from "@/ipc/index.ts";

import type { RuntimeSessionState } from "./session-info.ts";
import { SessionInfoDialog } from "./SessionInfoDialog.tsx";

const shells: Workbench[] = [];

beforeEach(() => {
  fakeRuntimeControls.reset();
  fakeAgents.reset();
});

afterEach(() => {
  for (const shell of shells.splice(0)) shell.dispose();
});

async function setupShell({
  inventory,
  herdr = false,
}: {
  inventory?: SessionInventoryClient;
  herdr?: boolean;
} = {}) {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "web", address: "web.test", tags: [] });
  const saved = (await hosts.list()).hosts.find((h) => h.label === "web");
  if (!saved) throw new Error("missing saved host");
  const projects = fakeProjects({
    home: "/home/me",
    folders: [
      { host: null, path: "/home/me" },
      { host: saved.id, path: "/srv/api" },
    ],
    hosts: () => [saved.id],
  });
  await projects.add({
    host: saved.id,
    path: "/srv/api",
    name: "api",
    origin: herdr ? "assignSession" : "manual",
  });
  const shell = new Workbench({
    sessions: fakeSessionsOver(projects),
    runtime: fakeRuntimeClient,
    agentSessions: fakeAgents,
    hosts,
    projects,
    ...(inventory ? { inventory } : {}),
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
  it("describes the requested Codex policy only for a session with known launch settings", async () => {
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
      const requested = "Tauminus requested supervised mode at launch.";
      await expect.element(mode.getByText(/Use \/status in this Codex session/u)).toBeVisible();
      await expect
        .element(mode)
        .toHaveAccessibleDescription(
          requested + " Use /status in this Codex session to check its permissions.",
        );
      const spec = terminal.spec;
      if (spec.kind !== "plain-agent" || !spec.key) throw new Error("missing launch key");
      fakeAgents.detach(spec.key);
      await expect.element(mode).toHaveAccessibleDescription(requested);
      fakeAgents.remove(spec.key);
      fakeAgents.restore(spec.key, "codex");
      await expect.element(mode.getByText("Launch mode unknown for this session.")).toBeVisible();
      await expect.element(mode).not.toHaveAccessibleDescription(/requested supervised mode/u);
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

  it("reports an observed launch and follows changes to the agent's mode, guard, and attachment", async () => {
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
      const supervised = mode.getByRole("radio", { name: "Supervised", exact: true });
      const full = mode.getByRole("radio", { name: "Full access", exact: true });
      await expect.element(supervised).toBeChecked();
      await expect
        .element(supervised)
        .toHaveAccessibleDescription("Actions the agent holds for approval wait for you.");
      await expect.element(full).toBeDisabled();
      await expect
        .element(full)
        .toHaveAccessibleDescription(
          "This host adapter cannot enforce guard changes on a running full-access agent.",
        );

      const spec = terminal.spec;
      if (spec.kind !== "plain-agent" || !spec.key) throw new Error("missing launch key");

      // Tagging the host prod disables Full access and shows the guarded reason.
      await shell.hosts.saveHost({
        id: saved.id,
        label: "web",
        address: "web.test",
        tags: ["prod"],
      });
      await expect.element(full).toBeDisabled();
      await expect
        .element(full)
        .toHaveAccessibleDescription("web is guarded. Agents can only run supervised here.");
      // This process was already running when the host was tagged; it has no
      // registration acknowledgement. Only an acknowledgement removes the alert.
      await expect.element(mode.getByRole("alert")).toBeVisible();

      // When a full-access session is running on a now-guarded host, show the restart warning.
      fakeAgents.report(spec.key, { launchMode: "fullAccess", guardedFullAccess: true });
      await expect.element(full).toBeChecked();
      await expect
        .element(
          mode.getByText(
            "The guard for this running process is unverified. End the process before continuing on this guarded host.",
          ),
        )
        .toBeVisible();

      fakeAgents.detach(spec.key);
      await expect
        .element(mode.getByText("The mode is locked while the session is detached."))
        .toBeVisible();
      await expect.element(supervised).toBeDisabled();
      await expect.element(full).toBeDisabled();

      fakeAgents.remove(spec.key);
      fakeAgents.restore(spec.key, "codex");
      await expect.element(mode.getByText("Launch mode unknown for this session.")).toBeVisible();
      await expect.element(supervised).not.toBeChecked();
      await expect.element(full).not.toBeChecked();
      // A retry that reaches the original launch can confirm its mode later.
      fakeAgents.report(spec.key, { launchMode: "supervised", attached: true });
      await expect.element(supervised).toBeChecked();
      expect(mode.getByText("Launch mode unknown for this session.").elements()).toHaveLength(0);
      expect(
        mode.getByText("The mode is locked while the session is detached.").elements(),
      ).toHaveLength(0);
    } finally {
      surface.remove();
    }
  });

  it("shows plain SSH details and connection lifecycle", async () => {
    const { shell, api } = await setupShell();
    expect(shell.tabs.newTerminalIn(api).ok).toBe(true);
    const tab = shell.workspace.activeTab!;

    await render(<SessionInfoDialog shell={shell} tab={tab} onClose={() => {}} />);
    const dialog = page.getByRole("dialog", { name: "web", exact: true });
    await expect.element(dialog.getByRole("heading", { name: "web", exact: true })).toBeVisible();
    await expect
      .element(dialog.getByRole("definition").filter({ hasText: /^web$/u }))
      .toBeVisible();
    await expect.element(dialog.getByText("api (/srv/api)")).toBeVisible();
    await expect.element(dialog.getByText("Plain SSH", { exact: true })).toBeVisible();
    await expect.element(dialog.getByText("Ends with its connection")).toBeVisible();
    await expect
      .element(dialog.getByText("Connection lost; remote process unverified"))
      .toBeVisible();
    await expect
      .element(dialog.getByText("Connection closed; remote process unverified"))
      .toBeVisible();
  });

  it("shows tmux version, session/window ids, attach state, pane cwd, and survival rows", async () => {
    const inv = new FakeSessionInventory();
    const { shell, saved, api } = await setupShell({ inventory: inv, herdr: true });
    fakeRuntimeControls.add(saved.id, {
      id: "$0",
      name: "build",
      witness: 1_700_000_100,
      windows: [
        { index: 0, name: "editor", panes: 1, startDir: "/srv/demo", currentDir: "/srv/demo/src" },
        { index: 1, name: "shell", panes: 1, startDir: "/srv/demo", currentDir: null },
      ],
    });
    await shell.inventory!.scan(saved.id);

    const key = { instance: "tmux:4242:1700000000", runtimeId: "$0" };
    expect(
      shell.tabs.attachRuntimeSession(saved.id, key, 1_700_000_100, {
        host: saved.id,
        project: api.id,
        kind: "terminal",
      }).ok,
    ).toBe(true);
    const starting = shell.workspace.activeTab!;
    // The session opens when its terminal is first shown.
    const host = document.createElement("div");
    document.body.append(host);
    shell.workspace.terminal(starting.focused)!.attach(host);
    await vi.waitFor(() => {
      expect(shell.runtimeTabs.runtimeInfo(starting.focused)?.attachState).toBe("Attached");
    });

    const tab = shell.workspace.activeTab!;
    shell.workspace.renameTab(tab.id, "Custom tab name");
    await shell.inventory!.setMapping(saved.id, key, api.id);
    await render(<SessionInfoDialog shell={shell} tab={tab} onClose={() => {}} />);
    const dialog = page.getByRole("dialog", { name: "build", exact: true });
    await expect.element(dialog.getByRole("heading", { name: "build", exact: true })).toBeVisible();
    await expect.element(dialog.getByText("web", { exact: true })).toBeVisible();
    await expect.element(dialog.getByText("api (/srv/api)")).toBeVisible();
    await expect.element(dialog.getByText("Created from Assign session")).toBeVisible();
    await expect.element(dialog.getByText("tmux", { exact: true })).toBeVisible();
    await expect.element(dialog.getByText("3.4")).toBeVisible();
    await expect.element(dialog.getByText("$0")).toBeVisible();
    await expect.element(dialog.getByText("tmux:4242:1700000000")).toBeVisible();
    await expect.element(dialog.getByText("Attached")).toBeVisible();
    await expect.element(dialog.getByText("Window 0").first()).toBeVisible();
    await expect.element(dialog.getByText("editor (active)")).toBeVisible();

    const pane = shell.workspace.terminal(tab.focused)!.tmuxPane;
    if (pane === undefined) throw new Error("missing attached tmux pane");
    shell.agentSessions!.start();
    const rowKey = { ...key, hostId: saved.id };
    await shell.hosts.saveHost({ id: saved.id, label: "web", address: "web.test", tags: ["prod"] });
    fakeAgents.restore(rowKey, "codex", pane + 1);
    fakeAgents.report(rowKey, {
      launchMode: "supervised",
      attached: true,
      guardRegistrationConfirmed: true,
    });
    const mode = dialog.getByRole("group", { name: "Agent mode" });
    expect(mode.elements()).toHaveLength(0);
    fakeAgents.report(rowKey, { pane });
    await expect.element(mode.getByRole("radio", { name: "Supervised" })).toBeChecked();
    await expect
      .element(mode.getByText("The guard acknowledged this process at launch."))
      .toBeVisible();
    await expect.element(mode.getByRole("alert")).not.toBeInTheDocument();
    fakeAgents.report(rowKey, { guardRegistrationConfirmed: false });
    await expect.element(mode.getByRole("alert")).toBeVisible();
    fakeAgents.report(rowKey, { pane: null });
    await expect.element(mode).not.toBeInTheDocument();

    await expect.element(dialog.getByText("Window 1").first()).toBeVisible();
    await expect
      .element(dialog.getByText("Working directory: /srv/demo/src").first())
      .toBeVisible();
    await expect.element(dialog.getByText("Working directory: Not reported")).toBeVisible();
    await expect.element(dialog.getByText("Starting directory: /srv/demo").last()).toBeVisible();
    await expect.element(dialog.getByText("Keeps running").first()).toBeVisible();
    await expect
      .element(dialog.getByRole("button", { name: "Remove mapping", exact: true }))
      .toBeVisible();
  });

  it("shows a failed first attach when a scanned session has ended", async () => {
    const { shell, saved } = await setupShell({ inventory: new FakeSessionInventory() });
    await shell.inventory!.scan(saved.id);
    const scanned = shell.inventory!.getSnapshot().get(saved.id)!.view!.sessions[0]!;
    fakeRuntimeControls.end(saved.id, scanned.id);
    expect(
      shell.tabs.attachRuntimeSession(
        saved.id,
        { instance: scanned.instance, runtimeId: scanned.id },
        scanned.witness!,
      ).ok,
    ).toBe(true);
    const tab = shell.workspace.activeTab!;
    const host = document.createElement("div");
    document.body.append(host);
    await render(<SessionInfoDialog shell={shell} tab={tab} onClose={() => {}} />);
    const dialog = page.getByRole("dialog", { name: scanned.name, exact: true });
    await expect.element(dialog.getByText("Attaching", { exact: true })).toBeVisible();
    shell.workspace.terminal(tab.focused)!.attach(host);
    await expect.element(dialog.getByText("Failed", { exact: true })).toBeVisible();
    await expect.element(dialog.getByText(/Failed: Session ended on host/u)).toBeVisible();
  });

  it("shows Unknown when runtime version is unreported and Herdr survival text", async () => {
    const view: SessionInventoryView = {
      scanning: false,
      scannedMs: 1_700_000_000_000,
      runtimes: [{ kind: "herdr", state: "running", version: null, reason: null }],
      sessions: [
        {
          runtime: "herdr",
          instance: "herdr:core-1",
          id: "t7",
          witness: 999,
          name: "herdr-tab",
          attached: 0,
          windows: [{ index: 0, id: 0, name: "main", panes: 1, startDir: null, currentDir: null }],
          placement: { kind: "unassigned", reason: "Window 0 is outside every project" },
          space: null,
          metadataUnavailable: false,
          paneDirectories: [],
        },
      ],
      skipped: 0,
      unassigned: 0,
      new: 0,
      failure: null,
      spaces: [],
    };
    const inv: SessionInventoryClient = {
      get: () => Promise.resolve(view),
      scan: () => Promise.resolve(view),
    };
    const { shell, saved, api } = await setupShell({ inventory: inv });
    await shell.inventory!.scan(saved.id);

    const key = { instance: "herdr:core-1", runtimeId: "t7" };
    shell.workspace.newTab(
      { host: saved.id, project: api.id, kind: "terminal" },
      { kind: "runtime", hostId: saved.id, label: saved.label, key, witness: 999, detached: true },
    );
    const tab = shell.workspace.activeTab!;

    await render(<SessionInfoDialog shell={shell} tab={tab} onClose={() => {}} />);
    const dialog = page.getByRole("dialog", { name: "herdr-tab", exact: true });
    await expect.element(dialog.getByText("Herdr", { exact: true })).toBeVisible();
    await expect.element(dialog.getByText("Unknown")).toBeVisible();
    await expect.element(dialog.getByText("Detached")).toBeVisible();
    await expect.element(dialog.getByText("t7")).toBeVisible();
    await expect.element(dialog.getByText("herdr:core-1")).toBeVisible();
    await expect.element(dialog.getByText("Working directory: Not reported")).toBeVisible();
    await expect.element(dialog.getByText("Depends on the runtime, announced first")).toBeVisible();
    await expect
      .element(dialog.getByText("Lost; a new shell can open in the old folder"))
      .toBeVisible();
  });

  it("shows Ended and Reattaching attach states", async () => {
    const { shell, saved, api } = await setupShell();
    const key = { instance: "tmux:4242:1700000000", runtimeId: "$1" };
    shell.workspace.newTab(
      { host: saved.id, project: api.id, kind: "terminal" },
      { kind: "runtime", hostId: saved.id, label: saved.label, key, witness: 101 },
    );
    const tab = shell.workspace.activeTab!;
    const base: RuntimeSessionState = {
      hostId: saved.id,
      label: saved.label,
      key,
      witness: 101,
      path: "control",
      control: undefined,
      windows: [{ window: 0, pane: 1, name: "tail" }],
      total: 1,
      active: 0,
      shownWindows: [{ window: 0, pane: tab.focused }],
      attachState: "Ended",
    };

    const view = await render(
      <SessionInfoDialog shell={shell} tab={tab} runtime={base} onClose={() => {}} />,
    );
    const dialog = page.getByRole("dialog");
    await expect.element(dialog.getByText("Ended", { exact: true })).toBeVisible();

    await view.rerender(
      <SessionInfoDialog
        shell={shell}
        tab={tab}
        runtime={{ ...base, attachState: "Reattaching" }}
        onClose={() => {}}
      />,
    );
    await expect.element(dialog.getByText("Reattaching", { exact: true })).toBeVisible();
  });
});
