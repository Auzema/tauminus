// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { userEvent } from "vitest/browser";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { SessionEvents } from "@/ipc/index.ts";
import { Launcher } from "./Launcher.tsx";
import { originOf } from "./origin.ts";

it.each([
  { hostId: null, custom: false },
  { hostId: "build-id", custom: false },
  { hostId: "build-id", custom: true },
])(
  "opens one foreground PTY from New tab on $hostId (custom $custom)",
  async ({ hostId, custom }) => {
    const preflight = new FakeInventory();
    await preflight.run(hostId);
    const settings = fakeSettings();
    if (custom && hostId)
      await settings.override(hostId, "agents.customExecutable", "/tools/test agent");
    if (hostId)
      await settings.override(
        hostId,
        custom ? "agents.customArgs" : "agents.codexArgs",
        '["--model","my model"]',
      );
    const app = new Workbench({
      settings,
      sessions: fakeSessions,
      hosts: fakeHosts(),
      vault: fakeVault(),
      preflight,
      userAgent: hostId ? "Windows" : "test",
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
      expect(view.getByRole("menuitemcheckbox").elements()).toHaveLength(0);
      const codex = view.getByRole("menuitem", { name: "Codex", exact: true });
      await expect.element(codex).toBeVisible();
      await expect.element(codex).not.toHaveAccessibleDescription(/Rescan/u);
      await expect.element(view.getByRole("menu")).not.toHaveAccessibleDescription(/Rescan/u);
      expect(newTab).not.toHaveBeenCalled();
      await view
        .getByRole("menuitem", { name: custom ? "Custom command" : "Codex", exact: true })
        .click();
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
        cli: custom ? "custom" : "codex",
      });
      expect(fakeAgents.starts.at(-1)).toMatchObject({
        hostId,
        folder: "/work",
        executable: custom ? "/tools/test agent" : null,
        args: hostId ? ["--model", "my model"] : [],
      });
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

it.each(["0.148.0", "0.177.4"])(
  "describes Codex on focus after the Windows inventory returns %s",
  async (version) => {
    const preflight = new FakeInventory();
    const inventory = await preflight.run(null);
    const codex = inventory.probes.find((probe) => probe.group === "codex")!.data[0]!;
    codex.version = version;
    codex.path = "C:\\Tools\\codex.exe";
    let release!: (value: typeof inventory) => void;
    const pending = new Promise<typeof inventory>((resolve) => {
      release = resolve;
    });
    vi.spyOn(preflight, "get").mockReturnValue(pending);
    const app = new Workbench({
      sessions: { ...fakeSessions, localShells: async () => [] },
      hosts: fakeHosts(),
      vault: fakeVault(),
      preflight,
      userAgent: "Windows",
      storage: undefined,
      root: document.documentElement,
      clipboard: undefined,
    });
    const newTab = vi.spyOn(app.workspace, "newTab");
    try {
      const view = await render(
        <Launcher
          shell={app}
          launcher={{
            at: { x: 0, y: 0, opener: document.body },
            target: { kind: "local" },
            menuId: undefined,
            fromStrip: true,
          }}
        />,
      );
      const shell = view.getByRole("menuitem", { name: "Default shell" });
      await expect.element(shell).toHaveFocus();
      const pendingAgent = view.getByRole("menuitem", { name: "Coding agent" });
      await expect.element(pendingAgent).toBeVisible();
      await expect.element(pendingAgent.getByText("Checking...", { exact: true })).toBeVisible();
      release(inventory);
      const item = view.getByRole("menuitem", { name: "Codex", exact: true });
      await expect.element(item).toBeVisible();
      await userEvent.keyboard("{ArrowDown}");
      await expect.element(item).toHaveFocus();
      await expect.element(item).not.toHaveAttribute("aria-disabled", "true");
      await expect.element(item).toHaveAccessibleDescription("codex");
      await expect.element(shell).toHaveAccessibleDescription("default");
      await expect
        .element(view.getByRole("menuitem", { name: "OpenCode", exact: true }))
        .not.toHaveAccessibleDescription(/Rescan/u);
      expect(newTab).not.toHaveBeenCalled();
    } finally {
      app.dispose();
    }
  },
);

it.each([
  { hostId: null, empty: false },
  { hostId: "build-id", empty: false },
  { hostId: "build-id", empty: true },
])(
  "reports agent inventory on $hostId without remote sign-in (empty $empty)",
  async ({ hostId, empty }) => {
    const preflight = new FakeInventory();
    const unchecked = await preflight.get(hostId);
    let finish!: () => void;
    vi.spyOn(preflight, "get").mockReturnValue(
      new Promise<typeof unchecked>((resolve, reject) => {
        finish = () => (empty ? resolve(unchecked) : reject(new Error("unavailable")));
      }),
    );
    const run = vi.spyOn(preflight, "run");
    const app = new Workbench({
      settings: fakeSettings(),
      sessions: fakeSessions,
      hosts: fakeHosts(),
      vault: fakeVault(),
      preflight,
      userAgent: "Windows",
      storage: undefined,
      root: document.documentElement,
      clipboard: undefined,
    });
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
            target: hostId ? { kind: "host", hostId, hostLabel: "build" } : { kind: "local" },
            menuId: undefined,
            fromStrip: true,
          }}
        />,
      );
      const row = view.getByRole("menuitem", { name: "Coding agent" });
      await expect
        .element(row)
        .toHaveAccessibleDescription(
          hostId ? /Loading saved agent inventory/u : /Checking for installed agent CLIs/u,
        );
      const settings = view.getByRole("menuitem", { name: "Agent CLI settings…" });
      await expect.element(settings).toBeEnabled();
      finish();
      const result = empty ? view.getByRole("menuitem", { name: "Codex", exact: true }) : row;
      const message = empty ? "Codex" : hostId ? "Load failed" : "Check failed";
      await expect.element(result.getByText(message, { exact: true })).toBeVisible();
      await expect
        .element(result)
        .toHaveAccessibleDescription(
          empty ? /inventory has not been checked/u : /Rescan in Settings/u,
        );
      await expect.element(result).toHaveAttribute("aria-disabled", "true");
      await expect.element(settings).toBeEnabled();
      expect(run).not.toHaveBeenCalled();
    } finally {
      app.dispose();
    }
  },
);
