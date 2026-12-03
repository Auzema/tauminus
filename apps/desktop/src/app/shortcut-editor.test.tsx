// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it } from "vitest";

import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeSnippets } from "@/ipc/fake-snippets.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { SettingsClient } from "@/ipc/index.ts";

import { AppShell } from "./shell.ts";

const shells: AppShell[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

async function shell(settings: SettingsClient = fakeSettings()): Promise<AppShell> {
  const made = new AppShell({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    snippets: fakeSnippets(() => []),
    settings,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(made);
  await made.settings.load();
  return made;
}

const press = (
  code: string,
  key: string,
  mods: { ctrl?: boolean; alt?: boolean; shift?: boolean },
) => ({
  code,
  key,
  ctrlKey: mods.ctrl ?? false,
  altKey: mods.alt ?? false,
  shiftKey: mods.shift ?? false,
  metaKey: false,
});

describe("the keymap the shell matches", () => {
  it("starts with the bindings the store holds", async () => {
    const settings = fakeSettings();
    await settings.set("input.keymap", JSON.stringify({ other: { "tab.new": ["f7"] } }));
    const app = await shell(settings);
    expect(app.keymap.match(press("F7", "F7", {}))).toBe("tab.new");
    expect(app.keymap.chords("tab.new")).toEqual(["f7"]);
  });

  it("follows a change the store reports and tells the views", async () => {
    const settings = fakeSettings();
    const app = await shell(settings);
    let told = 0;
    const stop = app.subscribe(() => {
      told += 1;
    });
    const views = await settings.set("input.keymap", JSON.stringify({ other: { "tab.new": [] } }));
    app.settings.take(views);
    stop();
    expect(app.keymap.chords("tab.new")).toEqual([]);
    expect(app.keymap.match(press("KeyT", "T", { ctrl: true, shift: true }))).toBeUndefined();
    expect(told).toBeGreaterThan(0);
  });

  it("ignores the old webview copy and reads only the store", async () => {
    localStorage.setItem("tauminus.keymap", JSON.stringify({ "tab.new": ["f8"] }));
    try {
      const app = await shell();
      expect(app.keymap.chords("tab.new")).toEqual(["ctrl+shift+t"]);
    } finally {
      localStorage.removeItem("tauminus.keymap");
    }
  });
});
