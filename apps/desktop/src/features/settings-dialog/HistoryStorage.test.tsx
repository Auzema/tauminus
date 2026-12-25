// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import "@/design/tokens.css";
import "@/design/primitives.css";
import { Workbench } from "@/app/workbench.ts";
import { fakeCommandOutputs } from "@/ipc/fake-command-outputs.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHistory } from "@/ipc/fake-history.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeRecordings } from "@/ipc/fake-recordings.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault, sharedFakeVault } from "@/ipc/fake-vault.ts";
import { SettingsMount } from "./controller.tsx";
import { HistoryStorage } from "./HistoryStorage.tsx";

const message = () => document.querySelector("output")?.textContent;
const button = (name: string) => page.getByRole("button", { name, exact: true });

it("keeps drafts during local export and retries only the selected host log after unlock", async () => {
  const hosts = fakeHosts();
  const lab = (await hosts.saveHost({ label: "Lab", address: "lab.test" })).hosts[0]!;
  const vault = fakeVault();
  await vault.create("export test");
  await vault.lock();
  const recordings = fakeRecordings(() => !vault.unlocked());
  recordings.seed("Local log", "[0]");
  const remote = await recordings.start("1", { cols: 80, rows: 24 }, "Lab log", lab.id, null);
  await recordings.stop("1");
  const read = vi.spyOn(recordings, "read");
  const settings = fakeSettings();
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts,
    history: fakeHistory(),
    recordings,
    settings,
    vault,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  const download = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
  try {
    await shell.hosts.load();
    shell.settings.open({ group: "workspace" });
    await render(
      <SettingsMount
        controller={shell.settings.controller}
        client={settings}
        historyShell={shell}
        hosts={[{ id: lab.id, name: "Lab" }]}
      />,
    );
    await button("On launch").click();
    await page.getByRole("option", { name: "New local terminal" }).click();
    await button("History & recordings").click();
    await button("Export one log...").click();
    await expect.element(button("Export Local log")).toBeVisible();
    expect(button("Export Lab log").query()).toBeNull();
    expect(button("Import recording").query()).toBeNull();
    await userEvent.keyboard("{Escape}");
    await expect.element(button("Apply")).toBeVisible();
    await button("Settings scope").click();
    await page.getByRole("option", { name: "Host: Lab" }).click();
    await button("Export one log...").click();
    await button("Export Lab log").click();
    const unlock = page.getByRole("dialog", { name: "Unlock vault to export" });
    await expect.element(unlock).toBeVisible();
    await userEvent.keyboard("{Escape}");
    await expect.element(button("Export Lab log")).toBeVisible();
    expect(download).not.toHaveBeenCalled();
    await button("Export Lab log").click();
    await unlock.getByLabelText("Master password").fill("export test");
    await button("Unlock").click();
    await expect.poll(() => download.mock.calls.length).toBe(1);
    expect(read.mock.calls.map(([id]) => id)).toEqual([remote.id, remote.id, remote.id]);
    await userEvent.keyboard("{Escape}");
    await expect.element(button("Apply")).toBeVisible();
  } finally {
    download.mockRestore();
    shell.dispose();
  }
});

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
    commandOutputs: fakeCommandOutputs(() => true),
    recordings,
    vault,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    await render(<HistoryStorage shell={shell} />);
    await expect.element(page.getByRole("heading", { name: "Storage and export" })).toBeVisible();
    await expect.element(page.getByText("Local session logs")).toBeVisible();
    const clear = page.getByRole("button", { name: "Delete all full output..." });
    await expect.element(clear).toBeDisabled();
    const output = page.getByRole("region", { name: "Full output storage" });
    await expect.element(output.getByText("Stored command output")).toBeVisible();
    await expect.element(output.getByText(/^This computer/)).toBeVisible();
    await expect.element(clear).toHaveAccessibleDescription("No full output is stored");
    const scope = page.getByRole("button", { name: "Delete scope" });
    await expect.element(scope).toHaveTextContent("Current tab");
    const choose = async (label: string) => {
      await scope.click();
      await page.getByRole("option", { name: label }).click();
    };
    const prepare = page.getByRole("button", { name: "Delete history and recordings..." });
    await choose("Local shell");
    await prepare.click();
    await page.getByRole("button", { name: /Delete for Local shell/ }).click();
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

it("keeps deletion on Lab with no tab, local, or all-device choice", async () => {
  const hosts = fakeHosts();
  const lab = (await hosts.saveHost({ label: "Lab", address: "lab.test" })).hosts[0]!;
  await hosts.saveHost({ label: "Build", address: "build.test" });
  const history = fakeHistory();
  const clear = vi.spyOn(history, "clear").mockResolvedValue(2);
  const recordings = fakeRecordings(() => false);
  const remove = vi
    .spyOn(recordings, "removeScope")
    .mockResolvedValue({ deleted: 1, active: 1, unclassified: 0 });
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts,
    history,
    recordings,
    vault: sharedFakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    await shell.hosts.load();
    const focus = vi
      .spyOn(shell.hostActions, "focusedHost")
      .mockReturnValue(shell.hosts.getSnapshot().view.hosts.find((h) => h.label === "Build"));
    await render(<HistoryStorage shell={shell} hostId={lab.id} />);
    await expect.element(page.getByRole("heading", { name: "Session logs · Lab" })).toBeVisible();
    await expect.element(page.getByText("Session logs for Lab")).toBeVisible();
    await expect.element(page.getByText("Lab only")).toBeVisible();
    expect(page.getByRole("button", { name: "Delete scope" }).query()).toBeNull();
    const prepare = page.getByRole("button", { name: "Delete history and recordings..." });
    await prepare.click();
    await page.getByRole("button", { name: "Cancel" }).click();
    expect(clear).not.toHaveBeenCalled();
    await prepare.click();
    await page.getByRole("button", { name: "Delete for Lab" }).click();
    await expect.poll(message).toContain("Kept 1 active recording");
    expect(clear).toHaveBeenCalledWith(lab.id);
    expect(remove).toHaveBeenCalledWith({ kind: "host", host: lab.id });
    const log = {
      id: "session-lab",
      host: lab.id,
      title: "Lab session",
      project: null,
      session: null,
      startedMs: null,
      durationMs: null,
      bytes: null,
      truncated: false,
      complete: true,
    };
    vi.spyOn(recordings, "list").mockResolvedValue([
      log,
      { ...log, id: "other", host: "build", title: "Build session" },
    ]);
    const trigger = page.getByRole("button", { name: "Export one log..." });
    await trigger.click();
    const dialog = page.getByRole("dialog", { name: "Export a log from Lab" });
    await expect.element(dialog.getByRole("button", { name: "Export Lab session" })).toBeVisible();
    expect(dialog.getByRole("button", { name: "Export Build session" }).query()).toBeNull();
    expect(dialog.getByRole("checkbox").query()).toBeNull();
    await userEvent.keyboard("{Escape}");
    await expect.element(trigger).toHaveFocus();
    await shell.hosts.saveHost({ id: lab.id, label: "Staging", address: "lab.test" });
    await trigger.click();
    await expect
      .element(page.getByRole("dialog", { name: "Export a log from Staging" }))
      .toBeVisible();
    await shell.hosts.deleteHost(lab.id);
    await expect
      .element(page.getByRole("alert"))
      .toHaveTextContent("This host is no longer saved.");
    expect(page.getByRole("dialog").query()).toBeNull();
    expect(focus).not.toHaveBeenCalled();
  } finally {
    shell.dispose();
  }
});
