// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { userEvent } from "vitest/browser";

import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { FakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";

import { Launcher } from "./Launcher.tsx";

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

/** The launcher on saved host "web", with `tags`, whose agents are found. */
async function launcherOn(tags: string[] = [], custom?: string) {
  const hosts = fakeHosts();
  const preflight = new FakeInventory();
  const settings = fakeSettings();
  const agents = new FakeAgents();
  await hosts.saveHost({ label: "web", address: "web.lan", tags });
  const shell = new Workbench({
    settings,
    agents: () => Promise.resolve(agents),
    sessions: fakeSessions,
    hosts,
    vault: fakeVault(),
    preflight,
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(shell);
  await shell.hosts.load();
  expect(shell.hosts.getSnapshot().view.hosts).toHaveLength(1);
  const hostId = shell.hosts.getSnapshot().view.hosts[0]!.id;
  if (custom) await settings.override(hostId, "agents.customExecutable", custom);
  const inventory = await preflight.run(hostId);
  const codexProbe = inventory.probes.find((p) => p.group === "codex")!;
  const installedAgent = codexProbe.data[0]!;
  for (const name of ["claude", "gemini"]) {
    const probe = inventory.probes.find((p) => p.group === name)!;
    probe.status = "found";
    probe.data = [{ ...installedAgent, name, path: "/usr/bin/" + name }];
  }
  vi.spyOn(preflight, "get").mockResolvedValue(inventory);
  vi.spyOn(shell.tabs, "launchPlace").mockReturnValue({
    host: "web",
    hostId,
    path: "/work",
    unavailable: undefined,
  });
  const open = () =>
    render(
      <Launcher
        shell={shell}
        launcher={{
          at: { x: 0, y: 0, opener: document.body },
          target: { kind: "host", hostId, hostLabel: "web" },
          menuId: undefined,
          fromStrip: true,
        }}
      />,
    );
  return { shell, hostId, view: await open(), open };
}

it.each(["C:\\work", undefined])("describes the phone launch location for %s", async (path) => {
  const { shell, hostId, view } = await launcherOn();
  vi.spyOn(shell.tabs, "launchPlace").mockReturnValue({
    host: "web",
    hostId,
    path,
    unavailable: undefined,
  });
  await view.rerender(
    <Launcher
      shell={shell}
      screen
      launcher={{
        at: { x: 0, y: 0, opener: document.body },
        target: { kind: "host", hostId, hostLabel: "web" },
        menuId: undefined,
        fromStrip: true,
      }}
    />,
  );
  const location = view.getByRole("region", { name: "New tab on web" });
  await expect.element(location.getByRole("button", { name: "Agent CLI settings…" })).toBeEnabled();
  await expect.element(location.getByRole("strong").filter({ hasText: "web" })).toBeVisible();
  await expect.element(location.getByText(path ?? "No project", { exact: true })).toBeVisible();
  expect(
    location.element().textContent?.includes("Terminals start in the host's default folder"),
  ).toBe(path !== undefined);
});

it("starts only the selected installed agent in the chosen task folder", async () => {
  const { shell, hostId, view } = await launcherOn([], "/tools/test agent");
  await view.unmount();
  const project = {
    id: "saved-project",
    name: "Work",
    path: "/work",
    host: hostId,
    home: false,
    hostKnown: true,
    order: 0,
    origin: { kind: "manual" as const },
  };
  const selection = {
    projectId: project.id,
    projectPath: project.path,
    branch: "task/one",
    path: "/work-task-one",
    identity: "reviewed-checkout",
  };
  const request = vi.spyOn(shell.tabs, "openPlainAgent");
  const showPicker = () =>
    render(
      <Launcher
        shell={shell}
        launcher={{
          at: { x: 0, y: 0, opener: document.body },
          menuId: undefined,
          fromStrip: false,
          target: { kind: "project", project },
          taskCheckout: selection,
        }}
      />,
    );
  const first = await showPicker();
  await expect
    .element(first.getByRole("menuitem", { name: "OpenCode", exact: true }))
    .toBeVisible();
  await userEvent.keyboard("{End}");
  await expect.element(first.getByRole("menuitem", { name: "Agent CLI settings…" })).toHaveFocus();
  await userEvent.keyboard("{ArrowUp}");
  await expect.element(first.getByRole("menuitem", { name: "Custom command" })).toHaveFocus();
  await userEvent.keyboard("{Escape}");
  expect(request).not.toHaveBeenCalled();
  await first.unmount();
  const reopened = await showPicker();
  await reopened.getByRole("menuitem", { name: "OpenCode", exact: true }).dblClick();
  await vi.waitFor(() =>
    expect(request.mock.calls.map(([launch]) => launch)).toEqual([
      expect.objectContaining({
        hostId,
        projectId: project.id,
        folder: selection.path,
        cli: "opencode",
        taskCheckout: selection,
      }),
    ]),
  );
});

it("offers the configured custom command on an ordinary host", async () => {
  const { view } = await launcherOn([], "/tools/test agent");
  await expect
    .element(view.getByRole("menuitem", { name: "Custom command", exact: true }))
    .toBeInTheDocument();
});

it("offers the configured custom command on a prod host as on any other", async () => {
  const { view } = await launcherOn(["prod"], "/tools/test agent");
  await expect
    .element(view.getByRole("menuitem", { name: "Custom command", exact: true }))
    .toBeInTheDocument();
});
