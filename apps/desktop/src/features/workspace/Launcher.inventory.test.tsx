// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { userEvent } from "vitest/browser";
import { Workbench } from "@/app/workbench.ts";
import { across, token } from "@/design/test-support.tsx";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { agentRows, commandName, Launcher } from "./Launcher.tsx";

it("lists found CLIs without missing agents or setup actions", async () => {
  const inventory = await new FakeInventory().run(null);
  const launch = vi.fn<(group: string) => void>();
  const rows = agentRows(inventory, undefined, launch);
  expect(rows.map((row) => row.label)).toEqual(["Codex", "OpenCode"]);
  expect(rows[0]!.hint).toBe("codex");
  rows[0]!.run!();
  expect(launch).toHaveBeenCalledExactlyOnceWith("codex");
  expect(commandName("C:\\Tools\\codex.exe")).toBe("codex");
});

it.each(["failed", "unsupported"])(
  "keeps the reason for a %s probe even with a previous path",
  async (status) => {
    const inventory = await new FakeInventory().run(null);
    const codex = inventory.probes.find((probe) => probe.group === "codex")!;
    codex.status = status;
    codex.reason = "Cannot check Codex";
    const launch = vi.fn<(group: string) => void>();
    const row = agentRows(inventory, undefined, launch).find((item) => item.label === "Codex")!;
    expect(row.reason).toBe(codex.reason);
    expect(row.run).toBeUndefined();
  },
);

it.each(["This computer", "web"])(
  "opens agent settings on %s when no CLI was found",
  async (host) => {
    const hosts = fakeHosts();
    const hostId =
      host === "web"
        ? (await hosts.saveHost({ label: host, address: "web.test", tags: [] })).hosts[0]!.id
        : null;
    const preflight = new FakeInventory();
    const inventory = await preflight.run(hostId);
    for (const probe of inventory.probes) {
      if (probe.group === "codex" || probe.group === "opencode") {
        probe.status = "notFound";
        probe.data = [];
      }
    }
    vi.spyOn(preflight, "get").mockResolvedValue(inventory);
    const shell = new Workbench({
      sessions: fakeSessions,
      hosts,
      vault: fakeVault(),
      settings: fakeSettings(),
      preflight,
      userAgent: "test",
      storage: undefined,
      root: document.documentElement,
      clipboard: undefined,
    });
    try {
      await shell.hosts.load();
      const view = await render(
        <Launcher
          shell={shell}
          launcher={{
            at: { x: 0, y: 0, opener: document.body },
            target: hostId ? { kind: "host", hostId, hostLabel: host } : { kind: "local" },
            menuId: undefined,
            fromStrip: true,
          }}
        />,
      );
      const agents = view.getByRole("group", { name: "Coding agents" });
      const items = agents.getByRole("menuitem");
      await expect.element(items).toHaveLength(2);
      const settings = items.nth(0);
      await expect.element(settings).toHaveAccessibleName("Agent CLI settings…");
      await expect.element(items.nth(1)).toHaveAccessibleName("Create task worktree…");
      if (hostId) await settings.hover();
      else await userEvent.keyboard("{End}{ArrowUp}{ArrowUp}{ArrowUp}");
      expect(across(() => getComputedStyle(settings.element()).color)).toEqual(
        across(() => token("--tm-muted")),
      );
      if (hostId) await settings.click();
      else await userEvent.keyboard("{Enter}");
      expect(shell.settings.controller.request).toStrictEqual(
        hostId ? { group: "agents", host: hostId } : { group: "agents" },
      );
    } finally {
      shell.dispose();
    }
  },
);
