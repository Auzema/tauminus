// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { VaultStore } from "./vault-store.ts";
import { VaultBackup } from "./VaultBackup.tsx";

it("clears passwords on cancellation, rejection and accepted restore, and reports the restart", async () => {
  const client = fakeVault();
  const backup = vi.spyOn(client, "saveBackup");
  const restore = vi
    .spyOn(client, "restoreBackup")
    .mockRejectedValueOnce(new Error("Password incorrect"))
    .mockResolvedValueOnce(true);
  const view = await render(<VaultBackup store={new VaultStore(client)} exists />);
  await view.getByRole("button", { name: "Back up settings and vault…" }).click();
  await view.getByLabelText("Vault master password").fill("synthetic-export");
  await view.getByRole("button", { name: "Cancel", exact: true }).click();
  expect(backup).not.toHaveBeenCalled();
  await view.getByRole("button", { name: "Restore settings and vault…" }).click();
  const password = page.getByLabelText("Backup master password");
  const current = page.getByLabelText("Current vault master password");
  await password.fill("wrong");
  await current.fill("synthetic-local");
  await view.getByRole("button", { name: "Choose backup to restore…" }).click();
  await expect.element(view.getByRole("status")).toHaveTextContent("Password incorrect");
  await expect.element(password).toHaveValue("");
  await expect.element(current).toHaveValue("");
  await password.fill("synthetic-backup");
  await current.fill("synthetic-local");
  await view.getByRole("button", { name: "Choose backup to restore…" }).click();
  expect(restore).toHaveBeenLastCalledWith("synthetic-backup", "synthetic-local");
  await expect
    .element(view.getByRole("status"))
    .toHaveTextContent(
      "Restore is ready. Quit Tauminus and open it again to use the restored settings and vault.",
    );
  await expect.element(current).not.toBeInTheDocument();
});
