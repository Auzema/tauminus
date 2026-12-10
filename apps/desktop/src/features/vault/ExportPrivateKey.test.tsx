// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { KeysPage } from "./KeysPage.tsx";

it("exports the selected identity only after a fresh password and explicit submission", async () => {
  const vault = fakeVault();
  await vault.create("disposable test master");
  const id = await vault.saveIdentity({ name: "Fixture SSH", generate: "ed25519" });
  await vault.saveIdentity({ name: "Other key", generate: "ed25519" });
  await vault.saveIdentity({ name: "Login only", user: "fixture" });
  const identity = (await vault.identities()).find((item) => item.id === id)!;
  const request = vi.spyOn(vault, "exportPrivateKey");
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
    await page.getByRole("button", { name: /Login only/u }).click();
    expect(page.getByRole("button", { name: "Export private key" }).elements()).toHaveLength(0);
    await page.getByRole("button", { name: "Back to vaults" }).click();
    await page.getByRole("button", { name: /Fixture SSH/u }).click();
    const start = page.getByRole("button", { name: "Export private key", exact: true });
    await start.click();
    const form = page.getByRole("form", { name: "Export private key" });
    await expect.element(form.getByText(id, { exact: true })).toBeVisible();
    await form.getByLabelText("Current vault master password").fill("cancelled fixture input");
    await form.getByRole("button", { name: "Cancel" }).click();
    expect(request).not.toHaveBeenCalled();
    await start.click();
    const field = form.getByLabelText("Current vault master password");
    await expect.element(field).toHaveValue("");
    await field.fill("wrong fixture master");
    await form.getByRole("button", { name: "Continue export" }).click();
    await expect.element(page.getByText("The master password is wrong.")).toBeVisible();
    await start.click();
    await field.fill("disposable test master");
    await form.getByRole("button", { name: "Continue export" }).click();
    await expect.element(page.getByText("Private key exported.")).toBeVisible();
    expect(request).toHaveBeenLastCalledWith(
      id,
      identity.name,
      identity.publicKey,
      "disposable test master",
    );
  } finally {
    shell.dispose();
  }
});
