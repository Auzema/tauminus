// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { FakeGuard, NOEXEC_REASON, WINDOWS_REASON } from "@/ipc/fake-guard.ts";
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
  await hosts.saveHost({ label: "web", address: "web.lan", tags });
  const shell = new Workbench({
    settings,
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
  await preflight.run(hostId);
  await prepare(guard, hostId);
  vi.spyOn(shell.tabs, "launchPlace").mockReturnValue({
    host: "web",
    hostId,
    path: "/work",
    unavailable: undefined,
  });
  const view = await render(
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
  return { shell, hostId, view };
}

/** Runs the install the fake offers, as a confirmed click would. */
async function install(guard: FakeGuard, hostId: string) {
  const status = (await guard.helperStatus(hostId)).helper;
  if (status.state !== "unavailable" || !status.offer) throw new Error("no offer");
  return guard.installHelper({ hostId, digest: status.offer.digest, confirmName: null });
}

const codex = (view: Awaited<ReturnType<typeof launcherOn>>["view"]) =>
  view.getByRole("menuitem", { name: "Codex", exact: true });

it("offers Install helper beside agents the missing helper makes unavailable, and opens it", async () => {
  const { shell, hostId, view } = await launcherOn();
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

it("lets agents start on an installed helper and on a host that is not guarded", async () => {
  const installed = await launcherOn(install);
  await expect.element(codex(installed.view)).toBeInTheDocument();
  await expect.element(codex(installed.view)).not.toHaveAttribute("data-reason");
  expect(installed.view.getByRole("menuitem", { name: /helper/ }).elements()).toHaveLength(0);
  await installed.view.unmount();
  const plain = await launcherOn(() => {}, []);
  await expect.element(codex(plain.view)).toBeInTheDocument();
  await expect.element(codex(plain.view)).not.toHaveAttribute("data-reason");
  expect(plain.view.getByRole("menuitem", { name: /helper/ }).elements()).toHaveLength(0);
});

it("gates the custom command as it gates the other agents", async () => {
  const missing = await launcherOn(() => {}, ["prod"], "/tools/test agent");
  const custom = missing.view.getByRole("menuitem", { name: "Custom command", exact: true });
  await expect
    .element(custom)
    .toHaveAttribute("data-reason", expect.stringContaining("not installed"));
  await missing.view.unmount();
  const installed = await launcherOn(install, ["prod"], "/tools/test agent");
  const runs = installed.view.getByRole("menuitem", { name: "Custom command", exact: true });
  await expect.element(runs).toBeInTheDocument();
  await expect.element(runs).not.toHaveAttribute("data-reason");
});

it("adds nothing while the helper is unread or installed", () => {
  const open = vi.fn<() => void>();
  expect(guardEntries(undefined, open)).toEqual({ reason: undefined, rows: [] });
  expect(guardEntries({ state: "installed", path: "/p", version: "1" }, open).rows).toHaveLength(0);
  expect(open).not.toHaveBeenCalled();
});
