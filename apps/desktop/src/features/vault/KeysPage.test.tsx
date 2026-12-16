// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { html } from "@/design/test-support.tsx";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";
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

/** Picks `label` in the host list Install on host uses. */
async function choose(label: string) {
  await page.getByRole("button", { name: "Host to install the key on" }).click();
  await page.getByRole("option", { name: label }).click();
}

it("keeps Install off for a host that cannot take a key, and on for another", async () => {
  const hosts = fakeHosts();
  const vault = fakeVault();
  await vault.create("fixture passphrase");
  await vault.saveIdentity({ name: "Deploy", generate: "ed25519" });
  await hosts.saveHost({ label: "Windows host", address: "win.test" });
  const { hosts: saved } = await hosts.saveHost({ label: "Linux host", address: "linux.test" });
  const windows = saved.find((h) => h.label === "Windows host")?.id;
  const linux = saved.find((h) => h.label === "Linux host")?.id;
  expect(windows && linux).toBeTruthy();
  const refusal = "the server runs OpenSSH for Windows, which cannot run this POSIX sh script";
  // Each call is a sign-in to the host; the Windows one refuses after it.
  const install = vi.spyOn(vault, "installKey").mockImplementation(async (_identity, host) => {
    if (host === windows) throw new SessionCommandError({ code: "unsupported", message: refusal });
  });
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
    await render(<KeysPage shell={shell} host={undefined} />);
    await page
      .getByRole("list", { name: "Identities" })
      .getByRole("button", { name: /^Deploy/u })
      .click();
    const button = page.getByRole("button", { name: "Install on host" });
    await choose("Windows host");
    await button.click();
    await expect.element(page.getByRole("alert")).toHaveTextContent(refusal);
    expect(install).toHaveBeenCalledTimes(1);
    // The host is known now: Install says why it is unavailable, and a
    // second click starts no second sign-in.
    await expect.element(button).toHaveAttribute("aria-disabled", "true");
    await expect.element(button).toHaveAccessibleDescription(/OpenSSH for Windows/u);
    html(button.element()).click();
    expect(install).toHaveBeenCalledTimes(1);
    await choose("Linux host");
    await expect.element(button).not.toHaveAttribute("aria-disabled");
    await button.click();
    await expect
      .element(page.getByText("The key is in authorized_keys on Linux host."))
      .toBeVisible();
    expect(install).toHaveBeenCalledTimes(2);
    expect(install.mock.calls.map((call) => call[1])).toEqual([windows, linux]);
    // Going back to the Windows host finds it still refused.
    await choose("Windows host");
    await expect.element(button).toHaveAttribute("aria-disabled", "true");
    html(button.element()).click();
    expect(install).toHaveBeenCalledTimes(2);
  } finally {
    shell.dispose();
  }
});
