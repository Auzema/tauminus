// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { KeysPage } from "./KeysPage.tsx";

it("keeps the identity when its saved host assignments cannot be loaded", async () => {
  const hosts = fakeHosts();
  const vault = fakeVault();
  await vault.create("test password");
  const id = await vault.saveIdentity({ name: "Release", user: "ops" });
  await hosts.saveHost({ label: "Build host", address: "build.test", settings: { identity: id } });
  const listing = vi.spyOn(hosts, "list").mockRejectedValueOnce(new Error("Unreadable hosts"));
  const shell = new Workbench({
    hosts,
    sessions: fakeSessions,
    vault,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    await shell.hosts.load();
    expect(shell.hosts.getSnapshot().status).toBe("failed");
    await render(<KeysPage shell={shell} host={undefined} />);
    const row = page.getByRole("button", { name: /Release/u });
    await expect.poll(() => row.query()?.textContent).toContain("Host assignments unavailable");
    await row.click();
    await page.getByRole("button", { name: "Delete", exact: true }).click();
    const warning = page.getByRole("group", { name: "Delete identity" });
    const confirm = warning.getByRole("button", { name: "Confirm delete" });
    await expect
      .poll(() => warning.query()?.textContent)
      .toContain("Host assignments are unavailable");
    await expect.element(confirm).toBeDisabled();
    await shell.hosts.load();
    await expect.poll(() => warning.query()?.textContent).toContain("Build host");
    await expect.element(confirm).toBeEnabled();
    listing.mockRejectedValueOnce(new Error("Unreadable hosts"));
    await shell.hosts.load();
    await expect.element(confirm).toBeDisabled();
    expect(await vault.identities()).toMatchObject([{ id, name: "Release" }]);
  } finally {
    shell.dispose();
  }
});
