// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { resetTheme, setTheme, THEMES } from "@/design/test-support.tsx";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { FAKE_SESSIONS } from "@/ipc/fake-inventory.ts";
import type { SessionInventoryView } from "@/ipc/index.ts";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { render } from "vitest-browser-react";
import { tauriAgents } from "@/ipc/agents.ts";
import { Workbench } from "@/app/workbench.ts";
import { agentRows, commandName, Launcher } from "./Launcher.tsx";

it.each(THEMES)(
  "renders the bundled 16px Antigravity mark for agy.exe in %s mode",
  async (theme) => {
    const inventory = await new FakeInventory().run(null);
    const executable = inventory.probes.find((probe) => probe.group === "agy")!.data[0]!;
    executable.path = "C:\\Program Files\\Antigravity\\agy.exe";
    const row = agentRows(inventory, false, vi.fn(), vi.fn()).find(
      (item) => item.label === "Antigravity",
    )!;
    expect(row.hint).toBe("agy");
    setTheme(theme);
    try {
      const view = await render(<div>{row.icon}</div>);
      const icon = view.container.querySelector<HTMLImageElement>("img[data-mark='Antigravity']");
      if (!icon) throw new Error("Expected the Antigravity launcher icon");
      await icon.decode();
      expect(getComputedStyle(document.documentElement).colorScheme).toBe(theme);
      expect(icon.getAttribute("src")).toBe("/logos/antigravity.svg");
      expect(icon.getAttribute("aria-hidden")).toBe("true");
      expect(icon.checkVisibility({ opacityProperty: true, visibilityProperty: true })).toBe(true);
      const { width, height } = icon.getBoundingClientRect();
      expect([width, height]).toEqual([16, 16]);
    } finally {
      resetTheme();
    }
  },
);

it("lists the installed executable and discloses missing agents with their setup action", async () => {
  const inventory = await new FakeInventory().run(null);
  const extras = inventory.probes.find((p) => p.group === "other-clis")!;
  const retired = { ...extras.data[0]!, name: "gemini", path: "/usr/bin/gemini" };
  extras.data.push(retired);
  inventory.probes.push({ ...extras, group: "gemini", data: [retired] });
  const toggle = vi.fn<() => void>();
  const setup = vi.fn<(url: string) => void>();
  const launch = vi.fn<(group: string, item?: { name: string; path: string }) => void>();
  const collapsed = agentRows(inventory, false, toggle, setup, undefined, launch);
  collapsed.find((row) => row.label === "Antigravity")!.run!();
  expect(launch).toHaveBeenCalledWith("agy");
  collapsed.find((row) => row.label === "aider")!.run!();
  expect(launch).toHaveBeenCalledWith(
    "custom",
    expect.objectContaining({ path: "/usr/bin/aider" }),
  );
  expect(collapsed.find((row) => row.label === "Codex")?.hint).toBe("codex");
  expect(commandName("C:\\Tools\\codex.exe")).toBe("codex");
  expect(collapsed.find((row) => row.label === "Claude Code")).toBeUndefined();
  const disclosure = collapsed.find((row) => row.expanded === false)!;
  disclosure.run!();
  expect(toggle).toHaveBeenCalledOnce();
  const expanded = agentRows(inventory, true, toggle, setup);
  expect(expanded.some((row) => /gemini/iu.test(row.label))).toBe(false);
  expect(extras.data).toContain(retired);
  expect(expanded.find((row) => row.label === "Claude Code")).toMatchObject({
    reason: "Not installed",
  });
  expanded.find((row) => row.label === "Setup Claude Code")!.run!();
  expect(setup).toHaveBeenCalledExactlyOnceWith("https://code.claude.com/docs/en/setup");
});
it("retries attachment after a stale shared scan and a full workspace without starting twice", async () => {
  const preflight = new FakeInventory();
  await preflight.run("build-id");
  type Key = { hostId: string; instance: string; runtimeId: string };
  let finish!: (key: Key) => void;
  const opened = new Promise<Key>((resolve) => {
    finish = resolve;
  });
  const start = vi.spyOn(tauriAgents, "start").mockReturnValueOnce(opened);
  let releaseScan!: (view: SessionInventoryView) => void;
  const older = new Promise<SessionInventoryView>((resolve) => {
    releaseScan = resolve;
  });
  const empty: SessionInventoryView = {
    scanning: false,
    scannedMs: 41,
    runtimes: [{ kind: "tmux", state: "running", reason: null, version: "3.4" }],
    sessions: [],
    skipped: 0,
    unassigned: 0,
    new: 0,
    failure: null,
    spaces: [],
  };
  const scan = vi
    .fn<(host: string) => Promise<SessionInventoryView>>()
    .mockReturnValueOnce(older)
    .mockResolvedValue({
      ...empty,
      scannedMs: 42,
      skipped: 1,
      sessions: [
        { ...FAKE_SESSIONS[0]!, instance: "other", id: "1", witness: 2 },
        { ...FAKE_SESSIONS[0]!, instance: "tmux", id: "1", witness: 17 },
      ],
    });
  const settings = fakeSettings();
  await settings.override("build-id", "agents.defaultRuntime", "tmux");
  await settings.set("agents.codexArgs", '["--model","default"]');
  await settings.override("build-id", "agents.codexArgs", '["--model","my model"]');
  const shell = new Workbench({
    agents: () => Promise.resolve(tauriAgents),
    settings,
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    preflight,
    inventory: { scan, get: async () => empty },
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  const store = shell.inventory!;
  const earlierScan = store.scan("build-id");
  const observeScans = vi.spyOn(store, "scan");
  const attachRuntimeSession = vi
    .spyOn(shell.tabs, "attachRuntimeSession")
    .mockReturnValue({ ok: false, reason: "Pane limit" });
  const notify = vi.spyOn(shell.hosts, "notify");
  let folder = "/work";
  vi.spyOn(shell.tabs, "launchPlace").mockImplementation(() => ({
    host: "build",
    hostId: "build-id",
    path: folder,
    unavailable: undefined,
  }));
  try {
    const view = await render(
      <Launcher
        shell={shell}
        launcher={{
          at: { x: 0, y: 0, opener: document.body },
          target: {
            kind: "project",
            project: {
              id: "proj",
              host: "build-id",
              hostKnown: true,
              path: "/work",
              name: "work",
              origin: { kind: "manual" },
              order: 1,
              home: false,
            },
          },
          menuId: undefined,
          fromStrip: true,
        }}
      />,
    );
    await view.getByRole("menuitem", { name: "Codex", exact: true }).click();
    await vi.waitFor(() =>
      expect(start).toHaveBeenCalledExactlyOnceWith({
        hostId: "build-id",
        cli: "codex",
        args: ["--model", "my model"],
        projectId: "proj",
        folder: "/work",
        executable: null,
      }),
    );
    expect(observeScans).not.toHaveBeenCalled();
    finish({ hostId: "build-id", instance: "tmux", runtimeId: "1" });
    await vi.waitFor(() => expect(observeScans).toHaveBeenCalledOnce());
    expect(scan).toHaveBeenCalledOnce();
    releaseScan(empty);
    await earlierScan;
    await vi.waitFor(() =>
      expect(notify).toHaveBeenCalledWith(expect.stringContaining("retry attaching")),
    );
    expect(attachRuntimeSession).not.toHaveBeenCalled();
    await view.getByRole("menuitem", { name: "Codex", exact: true }).click();
    await vi.waitFor(() =>
      expect(attachRuntimeSession).toHaveBeenCalledExactlyOnceWith(
        "build-id",
        { instance: "tmux", runtimeId: "1" },
        17,
        { host: "build-id", project: "proj", kind: "agent" },
      ),
    );
    expect(scan.mock.calls).toEqual([["build-id"], ["build-id"]]);
    const retryAfter = async (inconclusive: SessionInventoryView) => {
      notify.mockClear();
      scan.mockResolvedValueOnce(inconclusive);
      await view.getByRole("menuitem", { name: "Codex", exact: true }).click();
      await vi.waitFor(() =>
        expect(notify).toHaveBeenCalledWith(expect.stringContaining("retry attaching")),
      );
      expect(attachRuntimeSession).toHaveBeenCalledTimes(1);
      expect(start).toHaveBeenCalledOnce();
    };
    await retryAfter({ ...empty, skipped: 1 });
    await retryAfter({
      ...empty,
      runtimes: [{ ...empty.runtimes[0]!, sessionListComplete: false }],
    });
    await retryAfter({
      ...empty,
      runtimes: [{ kind: "tmux", state: "unconfirmed", reason: "timeout", version: null }],
    });
    await view.getByRole("menuitem", { name: "Codex", exact: true }).click();
    await vi.waitFor(() => expect(attachRuntimeSession).toHaveBeenCalledTimes(2));
    expect(start).toHaveBeenCalledOnce();
    scan.mockResolvedValueOnce({
      ...empty,
      skipped: 1,
      runtimes: [{ ...empty.runtimes[0]!, sessionListComplete: true }],
    });
    await view.getByRole("menuitem", { name: "Codex", exact: true }).click();
    await vi.waitFor(() =>
      expect(notify).toHaveBeenCalledWith(expect.stringContaining("session has ended")),
    );
    expect(start).toHaveBeenCalledOnce();
    start.mockResolvedValue({ hostId: "build-id", instance: "tmux", runtimeId: "1" });
    await view.getByRole("menuitem", { name: "Codex", exact: true }).click();
    await vi.waitFor(() => expect(attachRuntimeSession).toHaveBeenCalledTimes(3));
    expect(start).toHaveBeenCalledTimes(2);
    folder = "/moved";
    await view.getByRole("menuitem", { name: "Codex", exact: true }).click();
    await vi.waitFor(() => expect(attachRuntimeSession).toHaveBeenCalledTimes(4));
    expect(start).toHaveBeenCalledTimes(3);
    expect(start.mock.calls.at(-1)?.[0].folder).toBe("/moved");
    await settings.clearOverride("build-id", "agents.codexArgs");
    await view.getByRole("menuitem", { name: "Codex", exact: true }).click();
    await vi.waitFor(() => expect(start).toHaveBeenCalledTimes(4));
    expect(start.mock.calls.at(-1)?.[0].args).toEqual(["--model", "default"]);
  } finally {
    start.mockRestore();
    shell.dispose();
  }
});
