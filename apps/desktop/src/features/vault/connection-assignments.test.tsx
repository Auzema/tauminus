// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { SessionCommandError } from "@/ipc/index.ts";
import { KeysPage } from "./KeysPage.tsx";

it.each(["list", "overrides"] as const)(
  "requires readable %s before confirming deletion of an inherited identity",
  async (scope) => {
    const hosts = fakeHosts();
    const vault = fakeVault();
    const settings = fakeSettings();
    await vault.create("test password");
    const key = await vault.saveIdentity({ name: "Release", user: "ops" });
    await hosts.saveHost({ id: "build", label: "Builder", address: "build.test" });
    if (scope === "list") await settings.set("connections.identity", key);
    else await settings.override("build", "connections.identity", key);
    const read = vi.spyOn(settings, scope).mockRejectedValueOnce(new Error("Settings unavailable"));
    const shell = new Workbench({
      hosts,
      settings,
      vault,
      sessions: fakeSessions,
      userAgent: "test",
      storage: localStorage,
      root: document.documentElement,
      clipboard: undefined,
    });
    try {
      await Promise.all([shell.settings.load(), shell.hosts.load()]);
      await render(<KeysPage shell={shell} host={undefined} />);
      await page.getByRole("button", { name: /Release/u }).click();
      await page.getByRole("button", { name: "Delete", exact: true }).click();
      const warning = page.getByRole("group", { name: "Delete identity" });
      const confirm = warning.getByRole("button", { name: "Confirm delete" });
      expect(warning.query()?.textContent).toContain("Host assignments are unavailable");
      await expect.element(confirm).toBeDisabled();
      await warning.getByRole("button", { name: "Reload assignments" }).click();
      await expect.poll(() => warning.query()?.textContent).toContain("Builder");
      await expect.element(confirm).toBeEnabled();
      read.mockRejectedValueOnce(new Error("Settings unavailable"));
      await shell.settings.load();
      await expect.element(confirm).toBeDisabled();
      // An explicit host identity takes precedence over both settings scopes.
      await hosts.saveHost({
        id: "build",
        label: "Builder",
        address: "build.test",
        settings: { identity: key },
      });
      await shell.hosts.load();
      await expect.poll(() => warning.query()?.textContent).toContain("Builder");
      await expect.element(confirm).toBeEnabled();
      expect(await vault.identities()).toMatchObject([{ id: key }]);
    } finally {
      shell.dispose();
    }
  },
);

it("requires another confirmation with the refreshed host IDs and labels after a stale deletion", async () => {
  const hosts = fakeHosts();
  const settings = fakeSettings();
  const vault = fakeVault();
  await vault.create("test password");
  const key = await vault.saveIdentity({ name: "Release", user: "ops" });
  const shell = new Workbench({
    hosts,
    settings,
    vault,
    sessions: fakeSessions,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    await Promise.all([shell.settings.load(), shell.hosts.load()]);
    await render(<KeysPage shell={shell} host={undefined} />);
    await page.getByRole("button", { name: /Release/u }).click();
    await page.getByRole("button", { name: "Delete", exact: true }).click();
    const warning = page.getByRole("group", { name: "Delete identity" });
    const confirm = warning.getByRole("button", { name: "Confirm delete" });
    expect(warning.query()?.textContent).toContain("No host uses this identity.");
    await hosts.saveHost({ id: "build", label: "Builder", address: "build.test" });
    await settings.override("build", "connections.identity", key);
    const remove = vi
      .spyOn(vault, "deleteIdentity")
      .mockRejectedValueOnce(
        new SessionCommandError({ code: "needs_review", message: "Host assignments changed." }),
      );
    await confirm.click();
    await expect.poll(() => warning.query()?.textContent).toContain("Builder");
    expect(remove.mock.calls).toEqual([[key, []]]);
    expect(await vault.identities()).toMatchObject([{ id: key }]);
    await confirm.click();
    await expect.poll(() => vault.identities()).toEqual([]);
    expect(remove.mock.calls[1]).toEqual([key, [["build", "Builder"]]]);
  } finally {
    shell.dispose();
  }
});
