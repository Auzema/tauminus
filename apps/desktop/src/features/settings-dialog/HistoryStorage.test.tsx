// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHistory } from "@/ipc/fake-history.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeRecordings } from "@/ipc/fake-recordings.ts";
import { sharedFakeVault } from "@/ipc/fake-vault.ts";
import { HistoryStorage } from "./HistoryStorage.tsx";

const message = () => document.querySelector("output")?.textContent;

it("explains retained incomplete recordings and requires confirmation to include them", async () => {
  const recordings = fakeRecordings(() => false);
  const vault = sharedFakeVault();
  await vault.create("incomplete recording test");
  const remove = vi
    .spyOn(recordings, "removeScope")
    .mockResolvedValueOnce({ deleted: 1, active: 0, unclassified: 1 })
    .mockResolvedValueOnce({ deleted: 1, active: 1, unclassified: 0 });
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    history: fakeHistory(),
    recordings,
    vault,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    await render(<HistoryStorage shell={shell} />);
    const scope = page.getByRole("button", { name: "Delete scope" });
    const choose = async (label: string) => {
      await scope.click();
      await page.getByRole("option", { name: label }).click();
    };
    const prepare = page.getByRole("button", { name: "Delete history and recordings..." });
    await choose("This host");
    await prepare.click();
    await page.getByRole("button", { name: /Delete for This host/ }).click();
    await expect.poll(message).toContain("Kept 1 incomplete recording with missing metadata");
    expect(message()).toContain("Everything on this computer");
    expect(remove).toHaveBeenLastCalledWith({ kind: "host", host: null });
    await choose("Everything on this computer");
    await prepare.click();
    expect(remove).toHaveBeenCalledTimes(1);
    await page.getByRole("button", { name: "Delete for Everything on this computer" }).click();
    await expect.poll(message).toBe("Deleted 0 commands and 1 recording. Kept 1 active recording.");
    expect(remove).toHaveBeenLastCalledWith({ kind: "all" });
  } finally {
    shell.dispose();
  }
});
