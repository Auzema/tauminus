// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { userEvent } from "vitest/browser";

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
  const codexProbe = inventory.probes.find((p) => p.group === "codex")!;
  const installedAgent = codexProbe.data[0]!;
  codexProbe.data = [{ ...installedAgent, version: "0.172.0" }];
  for (const name of ["claude", "gemini"]) {
    const probe = inventory.probes.find((p) => p.group === name)!;
    probe.status = "found";
    probe.data = [{ ...installedAgent, name, path: "/usr/bin/" + name }];
  }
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
  await expect.element(codex(view)).toHaveAttribute("aria-disabled", "true");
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
  await expect.element(codex(view)).toHaveAttribute("aria-disabled", "true");
  expect(view.getByRole("menuitem", { name: "Install helper" }).elements()).toHaveLength(0);
  await view.getByRole("menuitem", { name: "Update helper" }).click();
  expect(shell.getState().guardHelper).toBe(hostId);
});

it("disables Codex with the host reason on Windows and with a noexec home", async () => {
  const windows = await launcherOn((guard, id) => guard.setHost(id, { windows: true }));
  await expect.element(codex(windows.view)).toHaveAttribute("data-reason", WINDOWS_REASON);
  await expect.element(codex(windows.view)).toHaveAttribute("aria-disabled", "true");
  expect(windows.view.getByRole("menuitem", { name: /helper/ }).elements()).toHaveLength(0);
  await windows.view.unmount();
  // A noexec home is found by an install; the status names it after that.
  const noExec = await launcherOn(async (guard, id) => {
    guard.setHost(id, { noExec: true });
    await install(guard, id);
  });
  await expect.element(codex(noExec.view)).toHaveAttribute("data-reason", NOEXEC_REASON);
  await expect.element(codex(noExec.view)).toHaveAttribute("aria-disabled", "true");
  expect(noExec.view.getByRole("menuitem", { name: /helper/ }).elements()).toHaveLength(0);
});

it.each([
  ["Claude Code", /^Claude Code is unavailable on guarded hosts\./],
  ["OpenCode", /^OpenCode has no verified tool-call guard integration\./],
  ["Gemini CLI", /^Gemini CLI has no verified tool-call guard integration\./],
] as const)(
  "explains why %s is disabled on a guarded host with the helper installed",
  async (name, reason) => {
    const { view } = await launcherOn(install);
    const item = view.getByRole("menuitem", { name, exact: true });
    await expect.element(item).toHaveAttribute("data-reason", expect.stringMatching(reason));
    await expect.element(item).toHaveAttribute("aria-disabled", "true");
  },
);

it.each([
  { name: "Codex", cli: "codex", host: "guarded with the helper installed", guarded: true },
  { name: "Claude Code", cli: "claude-code", host: "unguarded", guarded: false },
  { name: "Codex", cli: "codex", host: "unguarded", guarded: false },
  { name: "OpenCode", cli: "opencode", host: "unguarded", guarded: false },
  { name: "Gemini CLI", cli: "gemini-cli", host: "unguarded", guarded: false },
])("launches $name on a host that is $host", async ({ name, cli, guarded }) => {
  const { shell, hostId, view } = guarded
    ? await launcherOn(install)
    : await launcherOn(() => {}, []);
  const firstStart = fakeAgents.starts.length;
  await render(<Root shell={shell} />);
  const item = view.getByRole("menuitem", { name, exact: true });
  await expect.element(item).not.toHaveAttribute("data-reason");
  await expect.element(item).not.toHaveAttribute("aria-disabled", "true");
  expect(view.getByRole("menuitem", { name: /helper/ }).elements()).toHaveLength(0);
  await item.click();
  await vi.waitFor(() => {
    expect(fakeAgents.starts.slice(firstStart)).toEqual([
      expect.objectContaining({ cli, hostId, args: [] }),
    ]);
    const active = shell.workspace.activeTab;
    expect(active && shell.workspace.terminal(active.focused)?.getStatus().kind).toBe("running");
  });
});

it("starts only the selected installed agent in the chosen task folder", async () => {
  const { shell, hostId, view } = await launcherOn(() => {}, []);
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
    await expect.element(codex(reopened)).not.toHaveAttribute("data-reason");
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

it("offers Codex 0.174.0 on a guarded host with an installed helper", async () => {
  const { shell, hostId, view, open } = await launcherOn(install);
  await view.unmount();
  const inventory = await shell.preflight!.get(hostId);
  const probe = inventory.probes.find((p) => p.group === "codex")!;
  probe.data = [{ ...probe.data[0]!, version: "0.174.0" }];
  const reopened = await open();
  await expect.element(codex(reopened)).toBeInTheDocument();
  await expect.element(codex(reopened)).not.toHaveAttribute("aria-disabled", "true");
});

it("disables Codex on a guarded host when an unverified version is installed", async () => {
  const { shell, hostId, view, open } = await launcherOn(install);
  await view.unmount();
  const inventory = await shell.preflight!.get(hostId);
  const codexProbe = inventory.probes.find((p) => p.group === "codex")!;
  codexProbe.data = [{ ...codexProbe.data[0]!, version: "0.173.0" }];
  const reopened = await open();
  await expect
    .element(codex(reopened))
    .toHaveAttribute("data-reason", "Guarded Codex requires Codex CLI 0.172.0 or 0.174.0.");
  await expect.element(codex(reopened)).toHaveAttribute("aria-disabled", "true");
});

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
