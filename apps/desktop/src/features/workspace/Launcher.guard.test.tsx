// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { FakeGuard, NOEXEC_REASON, WINDOWS_REASON } from "@/ipc/fake-guard.ts";
import { FakeAgents, fakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";

import { guardEntries, Launcher } from "./Launcher.tsx";

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

type Prepare = (guard: FakeGuard, hostId: string) => Promise<unknown> | void;

/**
 * The launcher on saved host "web", guarded by its `prod` tag unless `tags`
 * says otherwise. `prepare` sets up the fake guard for the saved host's id
 * before the launcher reads it.
 */
async function launcherOn(prepare: Prepare = () => {}, tags: string[] = ["prod"], custom?: string) {
  const guard = new FakeGuard();
  const hosts = fakeHosts();
  const preflight = new FakeInventory();
  const settings = fakeSettings();
  const agents = new FakeAgents();
  agents.capabilityRows = ["codex", "opencode"].map((id) => ({
    id,
    name: id,
    launch: { state: "available" },
    guardedLaunch: { state: "unavailable", reason: id + " has no verified guard integration." },
    status: "process",
    statusNote: null,
    structured: { state: "available" },
    resume: { state: "available" },
    preToolHook:
      id === "codex"
        ? { state: "available" }
        : { state: "unavailable", reason: "No verified tool-call hook." },
  }));
  agents.capabilityRows.push({
    ...agents.capabilityRows[0]!,
    id: "claude-code",
    name: "Claude Code",
    guardedLaunch: { state: "unavailable", reason: "Claude cannot enforce the guard hook." },
  });
  await hosts.saveHost({ label: "web", address: "web.lan", tags });
  const shell = new Workbench({
    settings,
    agents: () => Promise.resolve(agents),
    sessions: fakeSessions,
    hosts,
    vault: fakeVault(),
    guard: () => Promise.resolve(guard),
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
  // The host's agents are found, so only the guard can make them unavailable.
  const inventory = await preflight.run(hostId);
  const claude = inventory.probes.find((p) => p.group === "claude")!;
  claude.status = "found";
  claude.data = [
    {
      ...inventory.probes.find((p) => p.group === "codex")!.data[0]!,
      name: "claude",
      path: "/usr/bin/claude",
    },
  ];
  vi.spyOn(preflight, "get").mockResolvedValue(inventory);
  await prepare(guard, hostId);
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
  await expect.element(location.getByRole("strong").filter({ hasText: "web" })).toBeVisible();
  await expect.element(location.getByText(path ?? "No project", { exact: true })).toBeVisible();
  expect(
    location.element().textContent?.includes("Terminals start in the host's default folder"),
  ).toBe(path !== undefined);
});

/** Runs the install the fake offers, as a confirmed click would. */
async function install(guard: FakeGuard, hostId: string) {
  const status = (await guard.helperStatus(hostId)).helper;
  if (status.state !== "unavailable" || !status.offer) throw new Error("no offer");
  return guard.installHelper({ hostId, digest: status.offer.digest, confirmName: null });
}

const claude = (view: Awaited<ReturnType<typeof launcherOn>>["view"]) =>
  view.getByRole("menuitem", { name: "Claude Code", exact: true });

const codex = (view: Awaited<ReturnType<typeof launcherOn>>["view"]) =>
  view.getByRole("menuitem", { name: "Codex", exact: true });

it("offers Install helper beside agents the missing helper makes unavailable, and opens it", async () => {
  const { shell, hostId, view } = await launcherOn();
  await expect
    .element(claude(view))
    .toHaveAttribute("data-reason", expect.stringContaining("not installed"));
  await expect
    .element(codex(view))
    .toHaveAttribute("data-reason", expect.stringContaining("not installed"));
  expect(view.getByRole("menuitem", { name: "Update helper" }).elements()).toHaveLength(0);
  await view.getByRole("menuitem", { name: "Install helper" }).click();
  expect(shell.getState().guardHelper).toBe(hostId);
  shell.hostActions.closeGuardHelper();
  expect(shell.getState().guardHelper).toBeUndefined();
});

it("offers Update helper for an older helper", async () => {
  const { shell, hostId, view } = await launcherOn((guard, id) =>
    guard.setHost(id, { older: "0.4.0" }),
  );
  await expect
    .element(codex(view))
    .toHaveAttribute("data-reason", expect.stringContaining("0.4.0"));
  expect(view.getByRole("menuitem", { name: "Install helper" }).elements()).toHaveLength(0);
  await view.getByRole("menuitem", { name: "Update helper" }).click();
  expect(shell.getState().guardHelper).toBe(hostId);
});

it("gives agents the reason only on a Windows host and a noexec home", async () => {
  const windows = await launcherOn((guard, id) => guard.setHost(id, { windows: true }));
  await expect.element(codex(windows.view)).toHaveAttribute("data-reason", WINDOWS_REASON);
  expect(windows.view.getByRole("menuitem", { name: /helper/ }).elements()).toHaveLength(0);
  await windows.view.unmount();
  // A noexec home is found by an install; the status names it after that.
  const noExec = await launcherOn(async (guard, id) => {
    guard.setHost(id, { noExec: true });
    await install(guard, id);
  });
  await expect.element(codex(noExec.view)).toHaveAttribute("data-reason", NOEXEC_REASON);
  expect(noExec.view.getByRole("menuitem", { name: /helper/ }).elements()).toHaveLength(0);
});

it("explains each guarded refusal after helper installation and permits ordinary launches", async () => {
  const installed = await launcherOn(install);
  await expect
    .element(claude(installed.view))
    .toHaveAttribute("data-reason", "Claude cannot enforce the guard hook.");
  await expect.element(claude(installed.view)).toHaveAttribute("aria-disabled", "true");
  await expect.element(codex(installed.view)).toBeInTheDocument();
  await expect
    .element(codex(installed.view))
    .toHaveAttribute("data-reason", "codex has no verified guard integration.");
  await expect
    .element(installed.view.getByRole("menuitem", { name: "OpenCode", exact: true }))
    .toHaveAttribute("data-reason", "opencode has no verified guard integration.");
  expect(installed.view.getByRole("menuitem", { name: /helper/ }).elements()).toHaveLength(0);
  await installed.view.unmount();
  const plain = await launcherOn(() => {}, []);
  const firstStart = fakeAgents.starts.length;
  await render(<Root shell={plain.shell} />);
  await expect.element(claude(plain.view)).not.toHaveAttribute("data-reason");
  await expect.element(codex(plain.view)).toBeInTheDocument();
  await expect.element(codex(plain.view)).not.toHaveAttribute("data-reason");
  expect(plain.view.getByRole("menuitem", { name: /helper/ }).elements()).toHaveLength(0);
  await plain.view.getByRole("menuitem", { name: "OpenCode", exact: true }).click();
  await vi.waitFor(() => {
    expect(fakeAgents.starts.slice(firstStart)).toEqual([
      expect.objectContaining({ cli: "opencode", hostId: plain.hostId, args: [] }),
    ]);
    const active = plain.shell.workspace.activeTab;
    expect(active && plain.shell.workspace.terminal(active.focused)?.getStatus().kind).toBe(
      "running",
    );
  });
});

it("keeps agents unavailable after a failed capability read and retries on reopening", async () => {
  const read = vi.spyOn(FakeAgents.prototype, "capabilities").mockRejectedValueOnce(new Error());
  try {
    const first = await launcherOn(install);
    await expect
      .element(codex(first.view))
      .toHaveAttribute(
        "data-reason",
        "Could not read guarded launch availability. Reopen New tab to retry.",
      );
    await expect.element(codex(first.view)).toHaveAttribute("aria-disabled", "true");
    await first.view.unmount();
    const reopened = await first.open();
    await expect
      .element(codex(reopened))
      .toHaveAttribute("data-reason", "codex has no verified guard integration.");
  } finally {
    read.mockRestore();
  }
});

it.each([
  ["missing", () => {}],
  ["installed", install],
] as const)(
  "omits configured custom commands on guarded hosts with a %s helper",
  async (_state, prepare) => {
    const { view } = await launcherOn(prepare, ["prod"], "/tools/test agent");
    await expect.element(codex(view)).toBeInTheDocument();
    expect(
      view.getByRole("menuitem", { name: "Custom command", exact: true }).elements(),
    ).toHaveLength(0);
  },
);

it("offers the configured custom command on an ordinary host", async () => {
  const { view } = await launcherOn(() => {}, [], "/tools/test agent");
  await expect
    .element(view.getByRole("menuitem", { name: "Custom command", exact: true }))
    .toBeInTheDocument();
});

it("adds nothing while the helper is unread or installed", () => {
  const open = vi.fn<() => void>();
  expect(guardEntries(undefined, open)).toEqual({ reason: undefined, rows: [] });
  expect(guardEntries({ state: "installed", path: "/p", version: "1" }, open).rows).toHaveLength(0);
  expect(open).not.toHaveBeenCalled();
});
