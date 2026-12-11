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

it("keeps a record that held a copied agent token off sync in the editor", async () => {
  const vault = fakeVault();
  await vault.create("fixture passphrase");
  const id = await vault.saveIdentity({
    name: "Codex key",
    password: "sk-fixtureAgentToken0123456789",
    sync: false,
  });
  const review = await vault.reviewAgentToken(null, "codex", id);
  await vault.copyAgentToken(review.review, null, "codex");
  // The record is marked before sharing can be asked for.
  await expect(vault.saveIdentity({ id, name: "Codex key", sync: true })).rejects.toThrow(
    "Agent tokens never sync",
  );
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
    await render(<KeysPage shell={shell} host={undefined} />);
    const row = page.getByRole("button", { name: /Codex key/u });
    await expect.poll(() => row.query()?.textContent).toContain("agent token, this device only");
    await row.click();
    await page.getByRole("button", { name: "Rename or edit" }).click();
    const share = page.getByRole("checkbox", { name: "Share through sync" });
    await expect.element(share).toBeDisabled();
    await expect.element(share).not.toBeChecked();
    // The reason sits in the sharing tooltip, as every other sharing note does.
    await expect
      .element(page.getByRole("button", { name: "Sharing details" }))
      .toHaveAccessibleDescription(
        "It held an agent token copied to a host. Agent tokens never sync, so it stays on this device.",
      );
    await page.getByRole("textbox", { name: "Name", exact: true }).fill("Codex token");
    await page.getByRole("button", { name: "Save", exact: true }).click();
    await expect
      .poll(async () => (await vault.identities()).map((i) => [i.name, i.sync, i.deviceOnly]))
      .toEqual([["Codex token", false, true]]);
  } finally {
    shell.dispose();
  }
});
