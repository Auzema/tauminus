// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { afterEach, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Root } from "./Root.tsx";
import { Workbench } from "./workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { InventoryView } from "@/ipc/preflight.ts";

let shell: Workbench;
afterEach(async () => {
  shell?.dispose();
  await page.viewport(1200, 760);
});

it("recovers a saved mark on unlock when the identity supplies only the key", async () => {
  await page.viewport(1200, 760);
  const vault = fakeVault();
  await vault.create("fixture password");
  const identity = await vault.saveIdentity({ name: "Build key", generate: "ed25519" });
  await vault.lock();
  const inventory = new FakeInventory();
  const empty = await inventory.get("web");
  const saved = await inventory.run("web");
  const get = vi
    .spyOn(inventory, "get")
    .mockImplementation(async (id) => (id === "web" && vault.unlocked() ? saved : empty));
  const run = vi.spyOn(inventory, "run");
  shell = new Workbench({
    hosts: fakeHosts(),
    vault,
    sessions: fakeSessions,
    preflight: inventory,
    userAgent: "test",
    storage: sessionStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  await shell.vault.refresh();
  await shell.hosts.saveHost({
    id: "web",
    label: "Key-only build host",
    address: "build.example",
    settings: { identity, user: "deploy" },
  });
  const screen = await render(<Root shell={shell} />);
  const row = screen.getByRole("treeitem", { name: "Key-only build host", exact: true });
  const mark = () => row.element().querySelector("[data-os]")?.getAttribute("data-os");
  await expect.poll(mark).toBe("");
  expect(get).toHaveBeenCalledWith("web");
  await shell.vault.unlock("fixture password");
  await expect.poll(mark).toBe("Ubuntu");
  expect(run).not.toHaveBeenCalled();
});

it.each(["jump", "identity", "vault user"] as const)(
  "clears the host mark and discards a pending result when only the %s changes",
  async (change) => {
    await page.viewport(390, 844);
    const settings = fakeSettings();
    const vault = fakeVault();
    await vault.create("fixture password");
    const login = await vault.saveIdentity({ name: "Deploy", user: "deploy" });
    const other = await vault.saveIdentity({ name: "Release", user: "release" });
    await settings.set("connections.identity", login);
    const inventory = new FakeInventory();
    const empty = await inventory.get("web");
    const first = await inventory.run("web");
    let stored = first;
    vi.spyOn(inventory, "get").mockImplementation(async (id) => (id === "web" ? stored : empty));
    let finish!: (result: InventoryView) => void;
    vi.spyOn(inventory, "run").mockImplementation(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    shell = new Workbench({
      hosts: fakeHosts(),
      vault,
      settings,
      sessions: fakeSessions,
      preflight: inventory,
      userAgent: "test",
      storage: sessionStorage,
      root: document.documentElement,
      clipboard: undefined,
    });
    await shell.settings.load();
    await shell.vault.refresh();
    await shell.hosts.saveHost({ id: "web", label: "Build machine", address: "10.0.0.2" });
    const screen = await render(<Root shell={shell} />);
    const nav = screen.getByRole("navigation", { name: "Workspace views" });
    await nav.getByRole("button", { name: "Hosts" }).click();
    const row = screen.getByRole("region", { name: "Build machine", exact: true });
    const mark = () => row.element().querySelector("[data-os]")?.getAttribute("data-os");
    await expect.poll(mark).toBe("Ubuntu");
    const pending = shell.preflight!.run("web");
    stored = empty;
    if (change === "jump") shell.settings.take(await settings.set("connections.jump", "bastion"));
    if (change === "identity")
      shell.settings.take(await settings.override("web", "connections.identity", other), "web");
    if (change === "vault user")
      await shell.vault.saveIdentity({ id: login, name: "Deploy", user: "replacement" });
    finish(first);
    expect(await pending).toBe(first);
    await expect.poll(mark).toBe("");
  },
);

it.each([
  { width: 1200, height: 760, phone: false },
  { width: 390, height: 844, phone: true },
])(
  "keeps the mark bound to the saved destination at $width × $height",
  async ({ width, height, phone }) => {
    await page.viewport(width, height);
    const inventory = new FakeInventory();
    const empty = await inventory.get("web");
    const mac = await inventory.run("web");
    mac.probes.find((probe) => probe.group === "os")!.data[0]!.name = "Darwin";
    let stored = mac;
    const read = vi
      .spyOn(inventory, "get")
      .mockImplementation(async (id) => (id === "web" ? stored : empty));
    let finish!: (view: InventoryView) => void;
    vi.spyOn(inventory, "run").mockImplementation(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    shell = new Workbench({
      hosts: fakeHosts(),
      vault: fakeVault(),
      sessions: fakeSessions,
      preflight: inventory,
      userAgent: "test",
      storage: sessionStorage,
      root: document.documentElement,
      clipboard: undefined,
    });
    const group = { id: "build", name: "Build", settings: { identity: "first-login" } };
    await shell.hosts.saveGroup(group);
    const host = { id: "web", group: group.id, label: "Build machine", address: "old.example" };
    await shell.hosts.saveHost(host);
    const screen = await render(<Root shell={shell} />);
    const nav = screen.getByRole("navigation", { name: "Workspace views" });
    if (phone) await nav.getByRole("button", { name: "Hosts" }).click();
    const row = screen.getByRole(phone ? "region" : "treeitem", { name: host.label, exact: true });
    const mark = () => row.element().querySelector("[data-os]")?.getAttribute("data-os");
    const reads = () => read.mock.calls.filter(([id]) => id === host.id).length;
    await expect.poll(mark).toBe("Darwin");
    const before = reads();
    await shell.hosts.saveHost({ ...host, notes: "New note" });
    expect(reads()).toBe(before);
    stored = empty;
    await shell.preflight!.get(host.id);
    expect(mark()).toBe("Darwin");

    const oldCheck = shell.preflight!.run(host.id);
    if (phone) await nav.getByRole("button", { name: "Terminal" }).click();
    const beforeMove = reads();
    await shell.hosts.saveHost({ ...host, address: "replacement.example" });
    expect(shell.hostSystems.system(host.id)).toBeUndefined();
    finish(mac);
    expect(await oldCheck).toBe(mac);
    expect(reads()).toBe(beforeMove + (phone ? 0 : 1));
    if (phone) await nav.getByRole("button", { name: "Hosts" }).click();
    await expect.poll(mark).toBe("");
    expect(reads()).toBe(beforeMove + 1);

    stored = await new FakeInventory().run(host.id);
    await shell.preflight!.get(host.id);
    await expect.poll(mark).toBe("Ubuntu");
    const pending = new Promise<InventoryView>((resolve) => {
      finish = resolve;
    });
    read.mockReturnValueOnce(pending);
    const oldRead = shell.preflight!.get(host.id);
    stored = empty;
    await shell.hosts.saveGroup({ ...group, settings: { identity: "replacement-login" } });
    finish(mac);
    await oldRead;
    await expect.poll(mark).toBe("");
  },
);
