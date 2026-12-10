// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { profileBackup } from "@/ipc/index.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { ProfileBackup, UnmatchedHostSettings } from "./ProfileBackup.tsx";

afterEach(() => {
  localStorage.removeItem("tauminus.recentRecoveryProfile");
  vi.restoreAllMocks();
});

it("requires matching backup passphrases and clears both fields after a cancelled picker", async () => {
  const save = vi.spyOn(profileBackup, "save").mockResolvedValue({ status: "ok", data: null });
  await render(<ProfileBackup />);
  await page.getByRole("button", { name: "Back up", exact: true }).click();
  const pass = page.getByLabelText("Backup passphrase", { exact: true });
  const confirm = page.getByLabelText("Confirm backup passphrase");
  const choose = page.getByRole("button", { name: "Choose backup file" });
  await pass.fill("synthetic passphrase");
  await confirm.fill("different passphrase");
  await expect.element(choose).toBeDisabled();
  await confirm.fill("synthetic passphrase");
  await choose.click();
  expect(save).toHaveBeenCalledExactlyOnceWith("synthetic passphrase");
  await page.getByRole("button", { name: "Back up", exact: true }).click();
  await expect.element(pass).toHaveValue("");
  await expect.element(confirm).toHaveValue("");
});

it("opens the receiver's profile ID only after a successful restore", async () => {
  const id = "00000000000000000000000000000001";
  vi.spyOn(profileBackup, "restore").mockResolvedValue({
    status: "ok",
    data: { id, flushConfirmed: false, receiptSaved: false, unmatchedHostCount: 1 },
  });
  const open = vi.spyOn(profileBackup, "open").mockResolvedValue({ status: "ok", data: null });
  await render(<ProfileBackup />);
  await page.getByRole("button", { name: "Restore backup" }).click();
  await page.getByLabelText("Backup passphrase", { exact: true }).fill("synthetic archive pass");
  await page.getByLabelText("Original vault master password").fill("synthetic master pass");
  await page.getByRole("button", { name: "Choose backup file" }).click();
  await expect.element(page.getByText(id, { exact: false })).toBeVisible();
  await expect
    .element(page.getByText("The filesystem could not confirm", { exact: false }))
    .toBeVisible();
  await expect.element(page.getByText("Keep this recovery ID", { exact: false })).toBeVisible();
  await expect.element(page.getByText(/1 host ID.*no matching host/)).toBeVisible();
  await expect
    .element(page.getByText(/Settings \u2192 Security \u2192 Unmatched host settings/u))
    .toBeVisible();
  await expect.element(page.getByText(/The recovered profile\u2019s/u)).toBeVisible();
  expect(open).not.toHaveBeenCalled();
  await page.getByRole("button", { name: "Open recovered profile" }).click();
  expect(open).toHaveBeenCalledExactlyOnceWith(id);
});

async function submitRestore() {
  await page.getByRole("button", { name: "Restore backup" }).click();
  await page.getByLabelText("Backup passphrase", { exact: true }).fill("synthetic backup receipt");
  await page.getByRole("button", { name: "Choose backup file" }).click();
}

it("keeps the receiving profile visible when Security remounts during a restore", async () => {
  const first = "1".repeat(32);
  const next = "2".repeat(32);
  localStorage.setItem("tauminus.recentRecoveryProfile", first);
  type Reply = Awaited<ReturnType<typeof profileBackup.restore>>;
  let finish!: (reply: Reply) => void;
  const pending = new Promise<Reply>((resolve) => {
    finish = resolve;
  });
  vi.spyOn(profileBackup, "restore")
    .mockReturnValueOnce(pending)
    .mockResolvedValue({ status: "ok", data: null });
  const open = vi.spyOn(profileBackup, "open").mockResolvedValue({ status: "ok", data: null });
  const initial = await render(<ProfileBackup />);

  await submitRestore();
  await initial.unmount();
  const mounted = await render(<ProfileBackup />);
  await expect.element(page.getByText(first, { exact: false })).toBeVisible();
  finish({
    status: "ok",
    data: { id: next, flushConfirmed: true, receiptSaved: false, unmatchedHostCount: 0 },
  });
  await expect.element(page.getByText(next, { exact: false })).toBeVisible();
  await submitRestore();
  await page.getByRole("button", { name: "Open recovered profile" }).click();
  expect(open).toHaveBeenCalledWith(next);
  await mounted.unmount();
  await render(<ProfileBackup />);
  await expect.element(page.getByText("Keep this recovery ID", { exact: false })).toBeVisible();
  await expect.element(page.getByText(next, { exact: false })).toBeVisible();
});

it("reports a published archive with unconfirmed durability", async () => {
  vi.spyOn(profileBackup, "save").mockResolvedValue({
    status: "ok",
    data: { flushConfirmed: false },
  });
  await render(<ProfileBackup />);
  await page.getByRole("button", { name: "Back up", exact: true }).click();
  await page.getByLabelText("Backup passphrase", { exact: true }).fill("synthetic backup receipt");
  await page.getByLabelText("Confirm backup passphrase").fill("synthetic backup receipt");
  await page.getByRole("button", { name: "Choose backup file" }).click();
  await expect
    .element(page.getByText("The filesystem could not confirm", { exact: false }))
    .toBeVisible();
});

it("waits for native receipt B before opening a profile on a fresh renderer", async () => {
  const a = "a".repeat(32);
  const b = "b".repeat(32);
  localStorage.setItem("tauminus.recentRecoveryProfile", a);
  vi.spyOn(profileBackup, "native").mockReturnValue(true);
  type Reply = Awaited<ReturnType<typeof profileBackup.recent>>;
  let finish!: (reply: Reply) => void;
  const pending = new Promise<Reply>((resolve) => {
    finish = resolve;
  });
  vi.spyOn(profileBackup, "recent").mockReturnValue(pending);
  const open = vi.spyOn(profileBackup, "open").mockResolvedValue({ status: "ok", data: null });
  await render(<ProfileBackup />);
  await expect
    .element(page.getByRole("button", { name: "Open recovered profile" }))
    .not.toBeInTheDocument();
  finish({
    status: "ok",
    data: { id: b, receiptSaved: false, flushConfirmed: true, unmatchedHostCount: 0 },
  });
  await expect.element(page.getByText(b, { exact: false })).toBeVisible();
  await expect.element(page.getByText("Keep this recovery ID", { exact: false })).toBeVisible();
  await page.getByRole("button", { name: "Open recovered profile" }).click();
  expect(open).toHaveBeenCalledExactlyOnceWith(b);
});

it("shows a missing host's saved identity for manual recovery without assigning it to another host", async () => {
  const client = fakeSettings();
  await client.override("old-database", "connections.identity", "legacy-login");
  await client.override("new-database", "connections.timeout", 17);
  const write = vi.spyOn(client, "override");
  const hosts = [{ id: "new-database", name: "Database" }];
  await render(<UnmatchedHostSettings client={client} hosts={hosts} />);
  await page.getByText("Unmatched host settings", { exact: true }).click();
  await expect.element(page.getByText("old-database", { exact: true })).toBeVisible();
  await expect.element(page.getByText("connections.identity", { exact: true })).toBeVisible();
  await expect.element(page.getByText("legacy-login", { exact: true })).toBeVisible();
  await expect
    .element(page.getByText(/verify the intended row\u2019s address and port/u))
    .toBeVisible();
  await expect.element(page.getByText(/Connections \u2192 Identity/u)).toBeVisible();
  await expect.element(page.getByText("new-database", { exact: true })).not.toBeInTheDocument();
  expect(write).not.toHaveBeenCalled();
});
