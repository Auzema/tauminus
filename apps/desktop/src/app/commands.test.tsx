// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";

import { ACTIONS } from "@/features/keymap/keymap.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";

import { CommandRegistry } from "./commands.ts";
import { AppShell } from "./shell.ts";

const shells: AppShell[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

/** A shell with no optional backend: sync, history, files and the rest are absent. */
function bare(settings = false): AppShell {
  const made = new AppShell({
    ...(settings ? { settings: fakeSettings() } : {}),
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(made);
  return made;
}

const stub = (id: string, available?: () => string | undefined, run = () => {}) => ({
  id,
  label: id,
  keywords: [],
  group: "App" as const,
  ...(available ? { available } : {}),
  run,
});

describe("CommandRegistry", () => {
  it("runs an available command", () => {
    const registry = new CommandRegistry();
    const run = vi.fn<() => void>();
    registry.register(stub("a", undefined, run));
    expect(registry.run("a")).toEqual({ status: "ran" });
    expect(run).toHaveBeenCalledOnce();
  });

  it("returns the reason of an unavailable command and does not run it", () => {
    const registry = new CommandRegistry();
    const run = vi.fn<() => void>();
    registry.register(stub("a", () => "Connect a host first", run));
    expect(registry.run("a")).toEqual({
      status: "unavailable",
      reason: "Connect a host first",
    });
    expect(registry.unavailableReason("a")).toBe("Connect a host first");
    expect(run).not.toHaveBeenCalled();
  });

  it("reads availability again on every run", () => {
    const registry = new CommandRegistry();
    let reason: string | undefined = "not yet";
    const run = vi.fn<() => void>();
    registry.register(stub("a", () => reason, run));
    registry.run("a");
    reason = undefined;
    registry.run("a");
    expect(run).toHaveBeenCalledOnce();
  });

  it("reports an unknown id, and refuses a second command under one id", () => {
    const registry = new CommandRegistry();
    expect(registry.run("nope")).toEqual({ status: "unknown" });
    registry.register(stub("a"));
    expect(() => registry.register(stub("a"))).toThrow(/registered twice/u);
  });

  it("logs a failing async handler and still reports ran", async () => {
    const registry = new CommandRegistry();
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    registry.register({
      ...stub("a"),
      run: () => Promise.reject(new Error("boom")),
    });
    expect(registry.run("a")).toEqual({ status: "ran" });
    await vi.waitFor(() => expect(warn).toHaveBeenCalled());
    warn.mockRestore();
  });
});

describe("the shell's commands", () => {
  it("registers every former keymap action under its own id", () => {
    // The 51 actions before #102: the 47 below, these 3 that #243 removed with the AI
    // assistant, and the saved workspaces dialog that #106 removed.
    const removed = ["ai.ask", "ai.explain", "ai.settings", "workspaces.open"];
    expect(ACTIONS.length + removed.length).toBe(51);
    for (const id of removed) expect(ACTIONS).not.toContain(id);
    const app = bare();
    const missing = ACTIONS.filter((action) => !app.commands.has(action));
    expect(missing).toEqual([]);
    expect(ACTIONS).toHaveLength(47);
  });

  it("gives every command a label, and lists the legacy dialogs under Host tools", () => {
    const app = bare();
    for (const command of app.commands.list()) expect(command.label.length).toBeGreaterThan(0);
    const hostTools = app.commands
      .list()
      .filter((c) => c.group === "Host tools")
      .map((c) => c.id);
    expect(hostTools).toEqual(
      expect.arrayContaining([
        "ssh.connect",
        "vault.open",
        "sync.open",
        "history.open",
        "forwards.open",
        "files.open",
        "snippets.open",
        "serial.open",
        "recordings.open",
        "triggers.open",
        "captures.open",
      ]),
    );
  });

  it("opens a legacy dialog through the bridge", () => {
    const app = bare();
    expect(app.commands.run("captures.open")).toEqual({ status: "ran" });
    expect(app.legacy.isOpen("captures")).toBe(true);
    expect(app.legacy.anyOpen()).toBe(true);
    app.legacy.close("captures");
    expect(app.legacy.anyOpen()).toBe(false);
  });

  it("does not open a dialog whose backend this window lacks, and says why", () => {
    const app = bare();
    expect(app.commands.run("sync.open")).toEqual({
      status: "unavailable",
      reason: "Sync is not available in this window",
    });
    expect(app.legacy.isOpen("sync")).toBe(false);
    expect(app.commands.run("serial.open").status).toBe("unavailable");
    expect(app.legacy.isOpen("serial")).toBe(false);
  });

  it("does not act on a tab that is not there", () => {
    const app = bare();
    expect(app.commands.run("tab.close")).toEqual({
      status: "unavailable",
      reason: "No tab is open",
    });
    expect(app.commands.run("pane.splitRight").status).toBe("unavailable");
    expect(app.workspace.getSnapshot().tabs).toHaveLength(0);
    expect(app.commands.run("tab.newLocal")).toEqual({ status: "ran" });
    expect(app.workspace.getSnapshot().tabs).toHaveLength(1);
    expect(app.commands.run("pane.splitRight")).toEqual({ status: "ran" });
  });

  it("says why a file view needs a saved host", () => {
    const app = bare();
    app.commands.run("tab.newLocal");
    expect(app.commands.unavailableReason("files.open")).toMatch(/not available/u);
  });

  it("tells the app menu's three entries apart: start screen and settings wait, with reasons", () => {
    const app = bare();
    expect(app.commands.run("app.startScreen")).toEqual({
      status: "unavailable",
      reason: expect.stringContaining("M2-15"),
    });
    expect(app.commands.get("app.settings")?.label).toBe("Settings");
    expect(app.commands.get("app.quit")?.label).toBe("Quit Tauminus");
  });

  it("Settings opens the dialog through the registry and Ctrl+comma, and says why it cannot without a store", () => {
    const without = bare();
    expect(without.commands.run("app.settings")).toEqual({
      status: "unavailable",
      reason: "Settings are not available in this window",
    });
    const app = bare(true);
    expect(app.commands.unavailableReason("app.settings")).toBeUndefined();
    expect(app.commands.run("app.settings")).toEqual({ status: "ran" });
    expect(app.settings.controller.request).toEqual({});
    app.settings.controller.close();
    const key = new KeyboardEvent("keydown", {
      key: ",",
      code: "Comma",
      ctrlKey: true,
      bubbles: true,
      cancelable: true,
    });
    expect(app.handleKey(key)).toBe(true);
    expect(key.defaultPrevented).toBe(true);
    expect(app.settings.controller.request).toEqual({});
  });

  it("applies the stored appearance at start and keeps no theme command", async () => {
    const client = fakeSettings();
    await client.set("appearance.theme", "dark");
    await client.set("appearance.density", "compact");
    const root = document.documentElement;
    const app = new AppShell({
      sessions: fakeSessions,
      hosts: fakeHosts(),
      vault: fakeVault(),
      userAgent: "test",
      storage: localStorage,
      root,
      clipboard: undefined,
      settings: client,
    });
    shells.push(app);
    await app.settings.load();
    expect(root.classList.contains("dark")).toBe(true);
    expect(root.getAttribute("data-density")).toBe("compact");
    expect(app.settings.theme).toBe("dark");
    expect(app.commands.get("theme.cycle")).toBeUndefined();
    root.classList.remove("dark");
    root.removeAttribute("data-density");
  });

  it("shows the reason for a key that cannot run, and keeps the key's default off", () => {
    const app = bare();
    const event = new KeyboardEvent("keydown", {
      key: "w",
      ctrlKey: true,
      shiftKey: true,
      bubbles: true,
      cancelable: true,
    });
    expect(app.handleKey(event)).toBe(true);
    expect(event.defaultPrevented).toBe(true);
    expect(app.hosts.getSnapshot().notice).toBe("No tab is open");
  });
});
