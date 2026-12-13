// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeSessionInventory } from "@/ipc/fake-inventory.ts";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { SessionEvents } from "@/ipc/index.ts";
import { Launcher } from "./Launcher.tsx";
import { originOf } from "./origin.ts";

it.each([
  { hostId: null, group: "codex", name: "Codex" },
  { hostId: "build-id", group: "codex", name: "Codex" },
  { hostId: "build-id", group: "custom", name: "Custom command" },
  { hostId: "build-id", group: "agy", name: "Antigravity" },
  { hostId: "build-id", group: "custom", name: "aider" },
])(
  "opens one foreground PTY from New tab on $hostId for $name",
  async ({ hostId, group, name }) => {
    const custom = group === "custom";
    const discovered = name === "aider";
    const preflight = new FakeInventory();
    await preflight.run(hostId);
    const settings = fakeSettings();
    if (custom && hostId)
      await settings.override(hostId, "agents.customExecutable", "/tools/test agent");
    if (hostId)
      await settings.override(hostId, "agents." + group + "Args", '["--model","my model"]');
    const app = new Workbench({
      settings,
      sessions: fakeSessions,
      hosts: fakeHosts(),
      vault: fakeVault(),
      preflight,
      userAgent: "test",
      storage: undefined,
      root: document.documentElement,
      clipboard: undefined,
    });
    const target = hostId
      ? { kind: "host" as const, hostId, hostLabel: "build" }
      : { kind: "local" as const };
    const newTab = vi.spyOn(app.workspace, "newTab").mockReturnValue({ ok: true });
    vi.spyOn(app.tabs, "launchPlace").mockReturnValue({
      host: hostId ?? "This computer",
      hostId,
      path: "/work",
      unavailable: undefined,
    });
    try {
      const view = await render(
        <Launcher
          shell={app}
          launcher={{
            at: { x: 0, y: 0, opener: document.body },
            target,
            menuId: undefined,
            fromStrip: true,
          }}
        />,
      );
      await expect
        .element(view.getByRole("menuitemcheckbox", { name: "Allow worktrees and workers" }))
        .not.toBeInTheDocument();
      await view.getByRole("menuitem", { name, exact: true }).click();
      await vi.waitFor(() => expect(newTab).toHaveBeenCalledOnce());
      const [placement, spec] = newTab.mock.calls[0]!;
      expect(placement).toMatchObject({ host: hostId, kind: "agent" });
      if (spec?.kind !== "plain-agent") throw new Error("Expected the plain PTY spec");
      expect(originOf(spec, hostId)).toBeUndefined();
      const events = {
        onOutput: vi.fn<SessionEvents["onOutput"]>(),
        onExit: vi.fn<SessionEvents["onExit"]>(),
      };
      const opened = await fakeSessions.open(spec, { cols: 80, rows: 24 }, events);
      const row = fakeAgents.rows().find((item) => item.key === opened.agentKey);
      expect(row).toMatchObject({
        activity: "starting",
        attached: true,
        cli: group === "agy" ? "antigravity" : group,
      });
      expect(fakeAgents.starts.at(-1)).toMatchObject({
        hostId,
        folder: "/work",
        executable: discovered ? "/usr/bin/aider" : custom ? "/tools/test agent" : null,
        args: hostId && !discovered ? ["--model", "my model"] : [],
      });
      expect(fakeAgents.starts.at(-1)?.orchestration).toBeUndefined();
      await expect(fakeSessions.open(spec, { cols: 80, rows: 24 }, events)).rejects.toThrow(
        "New tab",
      );
      await opened.close();
      expect(fakeAgents.rows()).not.toContain(row);
    } finally {
      app.dispose();
    }
  },
);

it.each(["OpenCode", "aider", "Custom command"])(
  "disables %s only while worktree and worker access is selected",
  async (name) => {
    const hosts = fakeHosts();
    const saved = await hosts.saveHost({ label: "build", address: "build.lan" });
    const hostId = saved.hosts[0]!.id;
    const preflight = new FakeInventory();
    await preflight.run(hostId);
    const settings = fakeSettings();
    await settings.override(hostId, "agents.defaultRuntime", "tmux");
    await settings.override(hostId, "agents.customExecutable", "/tools/test agent");
    const app = new Workbench({
      hosts,
      preflight,
      settings,
      inventory: new FakeSessionInventory(),
      sessions: fakeSessions,
      vault: fakeVault(),
      userAgent: "test",
      storage: undefined,
      root: document.documentElement,
      clipboard: undefined,
    });
    try {
      await app.hosts.load();
      vi.spyOn(app.tabs, "launchPlace").mockReturnValue({
        host: "build",
        hostId,
        path: "/work",
        unavailable: undefined,
      });
      const view = await render(
        <Launcher
          shell={app}
          launcher={{
            at: { x: 0, y: 0, opener: document.body },
            target: {
              kind: "project",
              project: {
                id: "work",
                host: hostId,
                hostKnown: true,
                path: "/work",
                name: "work",
                origin: { kind: "manual" },
                order: 0,
                home: false,
              },
            },
            menuId: undefined,
            fromStrip: true,
          }}
        />,
      );
      const access = view.getByRole("menuitemcheckbox", { name: "Allow worktrees and workers" });
      const row = view.getByRole("menuitem", { name, exact: true });
      await expect.element(access).not.toBeChecked();
      await expect.element(row).not.toHaveAttribute("aria-disabled", "true");
      await access.click();
      await expect.element(access).toBeChecked();
      await expect.element(row).toHaveAttribute("aria-disabled", "true");
      await expect.element(row).toHaveAccessibleDescription(/cannot enforce the run mode/u);
      await expect
        .element(view.getByRole("menuitem", { name: "Codex", exact: true }))
        .not.toHaveAttribute("aria-disabled", "true");
      await expect
        .element(view.getByRole("menuitem", { name: "Antigravity", exact: true }))
        .not.toHaveAttribute("aria-disabled", "true");
      await access.click();
      await expect.element(access).not.toBeChecked();
      await expect.element(row).not.toHaveAttribute("aria-disabled", "true");
    } finally {
      app.dispose();
    }
  },
);
