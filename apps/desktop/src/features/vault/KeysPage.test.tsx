// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { KeysPage } from "./KeysPage.tsx";

it("shows the system idle ceiling and lets the user choose a shorter timeout", async () => {
  const vault = fakeVault();
  await vault.create("fixture passphrase");
  const status = vault.status.bind(vault);
  vi.spyOn(vault, "status").mockImplementation(async () => {
    const current = await status();
    return { ...current, idleMinutes: Math.min(current.idleMinutes, 7), idleLimitMinutes: 7 };
  });
  const shell = new Workbench({
    hosts: fakeHosts(),
    sessions: fakeSessions,
    vault,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    const view = await render(<KeysPage shell={shell} host={undefined} />);
    await view.getByText("Settings", { exact: true }).click();
    await expect
      .element(view.getByText("System policy limits vault inactivity to 7 minutes."))
      .toBeVisible();
    const picker = view.getByRole("combobox", { name: "Lock after this long unused" });
    await expect.element(picker).toHaveValue("7");
    expect(
      Array.from(picker.element().querySelectorAll("option"))
        .map((option) => Number(option.value))
        .every((minutes) => minutes <= 7),
    ).toBe(true);
    await picker.selectOptions("5");
    await expect.poll(async () => (await status()).idleMinutes).toBe(5);
    await expect.element(picker).toHaveValue("5");
  } finally {
    shell.dispose();
  }
});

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

it("keeps a new identity draft on compact Back until the user discards it", async () => {
  const vault = fakeVault();
  await vault.create("fixture passphrase");
  const shell = new Workbench({
    hosts: fakeHosts(),
    sessions: fakeSessions,
    vault,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    await page.viewport(390, 844);
    const view = await render(<KeysPage shell={shell} host={undefined} compact />);
    const create = view.getByRole("button", { name: "Generate key" });
    await create.click();
    const editor = page.getByRole("dialog", { name: "New identity" });
    const name = editor.getByRole("textbox", { name: "Name", exact: true });
    await name.fill("Fixture identity");
    await editor.getByRole("button", { name: "Back", exact: true }).click();
    await editor.getByRole("button", { name: "Keep editing" }).click();
    await expect.element(name).toHaveValue("Fixture identity");
    await editor.getByRole("button", { name: "Back", exact: true }).click();
    await editor.getByRole("button", { name: "Discard", exact: true }).click();
    await expect.element(create).toBeVisible();
    expect(await vault.identities()).toEqual([]);
  } finally {
    shell.dispose();
    await page.viewport(1280, 900);
  }
});
