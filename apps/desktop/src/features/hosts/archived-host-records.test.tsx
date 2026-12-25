// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { choose, picker } from "@/design/select-testing.ts";
import { fakeOutputTaps, fakeSessions } from "@/ipc/fake.ts";
import { fakeHistory } from "@/ipc/fake-history.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeRecordings } from "@/ipc/fake-recordings.ts";
import { sharedFakeVault } from "@/ipc/fake-vault.ts";
import { HostToolsDialog } from "./HostToolsDialog.tsx";

it("retrieves saved commands and exports or deletes a single recording after its host is removed", async () => {
  const hosts = fakeHosts();
  const saved = await hosts.saveHost({
    label: "Retired",
    address: "retired.test",
    protocol: "ssh",
  });
  const retired = saved.hosts.find((item) => item.label === "Retired")!;
  const vault = sharedFakeVault();
  await vault.create("recording test password");
  const history = fakeHistory();
  const recordings = fakeRecordings(() => !vault.unlocked());
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts,
    history,
    recordings,
    vault,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  const capture = async (session: string, title: string, host: string | null) => {
    const item = await recordings.start(session, { cols: 80, rows: 24 }, title, host, null);
    fakeOutputTaps.get(session)!(title + " output\r\n");
    await recordings.stop(session);
    return item;
  };
  try {
    await history.record({
      host: retired.id,
      label: retired.label,
      command: "inspect retired",
      output: "archived command output",
    });
    await history.record({
      host: null,
      label: "Local",
      command: "inspect local",
      output: "local command output",
    });
    const archived = await capture("80", "Archived recording", retired.id);
    const sibling = await capture("81", "Another recording", retired.id);
    const local = await capture("82", "Local recording", null);
    await shell.hosts.load();
    await shell.hosts.deleteHost(retired.id);
    expect(shell.hosts.getSnapshot().view.hosts.some((h) => h.id === retired.id)).toBe(false);
    await render(
      <HostToolsDialog
        shell={shell}
        initialHost={null}
        initialSection="Terminal tools"
        initialTerminalTab="History"
        onClose={() => {}}
      />,
    );
    const all = page.getByRole("checkbox", { name: "Include all hosts, including removed hosts" });
    const commands = page.getByRole("list", { name: "Commands" });
    await expect.element(commands.getByText("inspect local", { exact: true })).toBeVisible();
    await expect
      .poll(() => commands.getByText("inspect retired", { exact: true }).all().length)
      .toBe(0);
    await all.click();
    await expect.element(commands.getByText("inspect retired", { exact: true })).toBeVisible();
    await choose(picker(page, "Saved history from removed hosts"), retired.id);
    await expect
      .poll(() => commands.getByText("inspect local", { exact: true }).all().length)
      .toBe(0);
    await commands.getByRole("button", { name: "Show output" }).click();
    await expect
      .element(commands.getByText("archived command output", { exact: true }))
      .toBeVisible();
    await expect.element(commands.getByRole("button", { name: "Copy" })).toBeEnabled();
    await expect.element(commands.getByRole("button", { name: "Put on input line" })).toBeEnabled();
    await page.getByRole("button", { name: "Delete history for Retired" }).click();
    await expect
      .element(
        page.getByText(
          `Delete all command history for Retired (${retired.id}), including commands outside these filters?`,
        ),
      )
      .toBeVisible();
    await page.getByRole("button", { name: "Confirm delete history" }).click();
    await expect.element(commands.getByText("inspect local", { exact: true })).toBeVisible();
    await expect
      .poll(() => commands.getByText("inspect retired", { exact: true }).all().length)
      .toBe(0);
    await page.getByRole("tab", { name: "Session logs" }).click();
    const logs = page.getByRole("tabpanel", { name: "Session logs" });
    await expect.element(logs.getByText(`Removed host (${retired.id})`).first()).toBeVisible();
    const exported = vi.spyOn(URL, "createObjectURL");
    const click = vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(() => {});
    try {
      await logs.getByRole("button", { name: "Export Archived recording" }).click();
      await expect.poll(() => click.mock.calls.length).toBe(1);
      const file = exported.mock.calls.at(-1)?.[0];
      if (!(file instanceof Blob)) throw Error("Expected a recording download");
      const cast = await file.text();
      expect(cast).toContain("Archived recording output");
      expect(cast).not.toContain("Local recording output");
    } finally {
      click.mockRestore();
      exported.mockRestore();
    }
    await logs.getByRole("button", { name: "Delete Archived recording" }).click();
    await logs.getByRole("button", { name: "Delete recording", exact: true }).click();
    await expect
      .poll(async () => (await recordings.list()).map((r) => r.id).toSorted())
      .toEqual([sibling.id, local.id].toSorted());
    expect((await recordings.list()).some((r) => r.id === archived.id)).toBe(false);
  } finally {
    shell.dispose();
  }
});
