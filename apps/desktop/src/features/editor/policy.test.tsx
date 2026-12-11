// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, it } from "vitest";

import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";

import { editorPolicy } from "./policy.ts";

const shells: Workbench[] = [];
afterEach(() => {
  for (const shell of shells.splice(0)) shell.dispose();
});

async function app() {
  const settings = fakeSettings();
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    settings,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(shell);
  await shell.settings.load();
  await shell.hosts.load();
  return { shell, settings };
}

it("tells the editor when the auto save setting changes, as when the host list does", async () => {
  const { shell, settings } = await app();
  const policy = editorPolicy(shell);
  let told = 0;
  const stop = policy.watch?.(() => (told += 1));
  expect(policy.autoSave?.()).toBe(true);

  // Turned off and on in Settings: each change reaches the editor.
  shell.settings.take(await settings.set("files.autoSave", false));
  expect(policy.autoSave?.()).toBe(false);
  expect(told).toBe(1);
  shell.settings.take(await settings.set("files.autoSave", true));
  expect(policy.autoSave?.()).toBe(true);
  expect(told).toBe(2);

  // A host edit reaches the editor too. A production host saves by itself
  // as any other host does; an unknown one saves by hand.
  await shell.hosts.saveHost({ label: "web", address: "web.test", tags: [] });
  const id = shell.hosts.getSnapshot().view.hosts.find((h) => h.label === "web")?.id;
  if (!id) throw new Error("no host");
  expect(told).toBeGreaterThan(2);
  expect(policy.hostManual?.(id)).toBeUndefined();
  const before = told;
  await shell.hosts.saveHost({ id, label: "web", address: "web.test", tags: ["prod"] });
  expect(told).toBeGreaterThan(before);
  expect(policy.hostManual?.(id)).toBeUndefined();
  expect(policy.hostManual?.("gone")).toBe(
    "The host's policy is not known here, so this file saves by hand.",
  );
  expect(policy.hostManual?.(null)).toBeUndefined();

  // Stopped, it hears neither.
  if (typeof stop === "function") stop();
  const after = told;
  shell.settings.take(await settings.set("files.autoSave", false));
  await shell.hosts.saveHost({ label: "db", address: "db.test", tags: ["prod"] });
  expect(told).toBe(after);
});
