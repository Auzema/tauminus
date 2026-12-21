// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/design/tokens.css";
import "@/design/primitives.css";
import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeTriggers } from "@/ipc/fake-triggers.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { SettingsDialog } from "./SettingsDialog.tsx";

it("keeps a new set's Save disabled across navigation until its create finishes", async () => {
  const triggers = fakeTriggers(() => []);
  const persist = triggers.save.bind(triggers);
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const save = vi.spyOn(triggers, "save").mockImplementation(async (input) => {
    await pending;
    return persist(input);
  });
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    triggers,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    const settings = await render(
      <SettingsDialog
        group="notifications"
        client={fakeSettings()}
        hosts={[]}
        historyShell={shell}
        onClose={() => {}}
      />,
    );
    await settings.getByText("Highlights", { exact: true }).click();
    await settings.getByRole("button", { name: "New set" }).click();
    await settings.getByLabelText("Name", { exact: true }).fill("One set");
    await settings.getByLabelText("Rule 1 pattern").fill("WARN");
    const submit = settings.getByRole("button", { name: "Save", exact: true });
    await submit.click();
    await expect.element(submit).toBeDisabled();
    await settings.getByRole("button", { name: "Appearance & preferences", exact: true }).click();
    await settings.getByRole("button", { name: "Notifications", exact: true }).click();
    await expect.element(submit).toBeDisabled();
    expect(save).toHaveBeenCalledTimes(1);
    finish();
    await expect.element(settings.getByRole("button", { name: "Edit One set" })).toBeVisible();
    expect((await triggers.list()).map((set) => set.name)).toEqual(["One set"]);
  } finally {
    finish();
    shell.dispose();
  }
});
