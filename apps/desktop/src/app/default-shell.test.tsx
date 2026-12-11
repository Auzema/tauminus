// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeInventory, fakePreflight } from "@/ipc/fake-preflight.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";

const apps: Workbench[] = [];
beforeEach(() => fakeInventory.reset());
afterEach(() => {
  for (const app of apps.splice(0)) app.dispose();
});

async function start() {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "web", address: "web.test", tags: [] });
  const projects = fakeProjects({
    home: "/home/me",
    folders: [{ host: null, path: "/home/me" }],
    hosts: () => [],
    windowsHosts: [],
  });
  const app = new Workbench({
    sessions: fakeSessionsOver(projects),
    projects,
    hosts,
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
    settings: fakeSettings(),
    preflight: fakePreflight(),
  });
  apps.push(app);
  await app.hosts.load();
  await app.projects.load();
  await render(
    <div style={{ height: 600 }}>
      <Root shell={app} />
    </div>,
  );
  return app;
}

describe("default shell", () => {
  it("applies to the next terminal and never to one already open", async () => {
    const app = await start();
    await fakePreflight().run(null);

    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    await vi.waitFor(() => expect(fakeInventory.launches).toHaveLength(1));
    expect(fakeInventory.launches[0]).toEqual({ host: null, shell: "/bin/bash" });

    app.settings.open({ group: "terminal" });
    await page.getByRole("button", { name: "Default shell", exact: true }).click();
    await page.getByRole("option", { name: /fish/ }).click();
    await vi.waitFor(async () =>
      expect((await fakePreflight().get(null)).defaultShell).toBe("/usr/bin/fish"),
    );

    // The launcher lists the new default first, and the next terminal starts it.
    expect((await app.hostActions.localShells())[0]).toMatchObject({
      path: "/usr/bin/fish",
      default: true,
    });
    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    await vi.waitFor(() => expect(fakeInventory.launches).toHaveLength(2));
    expect(fakeInventory.launches[1]).toEqual({ host: null, shell: "/usr/bin/fish" });
    // The first terminal started bash and is not restarted or changed.
    expect(fakeInventory.launches[0]).toEqual({ host: null, shell: "/bin/bash" });
    expect(fakeInventory.launches).toHaveLength(2);
  });

  it("refuses a shell the check did not find", async () => {
    await fakePreflight().run(null);
    await expect(fakePreflight().setDefaultShell(null, "/tmp/evil")).rejects.toThrow(
      /not a valid discovered shell/,
    );
    expect((await fakePreflight().get(null)).defaultShell).toBeNull();
  });
});
