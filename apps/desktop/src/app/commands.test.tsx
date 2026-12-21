// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { ACTIONS, displayChord } from "@/features/keymap/keymap.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { ProjectsClient } from "@/ipc/index.ts";

import { groupCommands } from "./command-match.ts";
import { paletteCommands } from "./palette-commands.ts";
import { CommandRegistry } from "./commands.ts";
import { Palette } from "./Palette.tsx";
import { Workbench } from "@/app/workbench.ts";

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

/** A shell with no optional backend: sync, history, files and the rest are absent. */
function bare(settings = false, userAgent = "test", projects?: ProjectsClient): Workbench {
  const made = new Workbench({
    ...(settings ? { settings: fakeSettings() } : {}),
    ...(projects ? { projects } : {}),
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    userAgent,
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
  group: "Navigate" as const,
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

  it("lets a key go on to the terminal only for a command that asks to, while it cannot run", () => {
    const registry = new CommandRegistry();
    let reason: string | undefined = "No command to move to";
    registry.register({ ...stub("jump", () => reason), keyPassesWhenUnavailable: true });
    registry.register(stub("other", () => "never"));
    expect(registry.passesKey("jump")).toBe(true);
    expect(registry.passesKey("other")).toBe(false);
    reason = undefined;
    expect(registry.passesKey("jump")).toBe(false);
  });

  it("leaves a key to a text field outside the terminal for a command that asks to", () => {
    const registry = new CommandRegistry();
    registry.register({ ...stub("jump"), keyLeftToFields: true });
    registry.register(stub("other"));
    const field = document.createElement("textarea");
    const terminal = document.createElement("div");
    terminal.className = "xterm";
    const input = terminal.appendChild(document.createElement("textarea"));
    expect(registry.passesKey("jump", field)).toBe(true);
    expect(registry.passesKey("other", field)).toBe(false);
    expect(registry.passesKey("jump", input)).toBe(false);
    expect(registry.passesKey("jump", document.createElement("button"))).toBe(false);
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
  it.each(["Linux", "Macintosh"])(
    "registers a handler for every shortcut action on %s",
    (platform) => {
      const app = bare(false, platform);
      for (const action of ACTIONS) expect(app.commands.get(action)?.run).toBeTypeOf("function");
    },
  );

  it.each(["Linux", "Macintosh"])(
    "renders every command's active binding on %s",
    async (platform) => {
      const app = bare(false, platform);
      app.setPaletteOpen(true);
      await render(<Palette shell={app} />);
      const options = Array.from(document.querySelectorAll('[role="option"]'));
      for (const action of ACTIONS) {
        if (
          ["palette.open", "hosts.importMobaXterm", "hosts.importPutty", "updates.auto"].includes(
            action,
          )
        ) {
          continue;
        }
        const row = options.find((option) => option.id.endsWith(`-${action}`));
        const chord = app.keymap.chords(action)[0];
        expect(row).toBeDefined();
        expect(row?.querySelector("kbd")?.textContent).toBe(
          chord ? displayChord(chord, app.platform) : undefined,
        );
      }
    },
  );

  it.each(["Linux", "Macintosh"])(
    "leaves copy, paste and clear to a text field outside the terminal on %s",
    (platform) => {
      const app = bare(false, platform);
      const field = document.body.appendChild(document.createElement("input"));
      const terminal = document.body.appendChild(document.createElement("div"));
      terminal.className = "xterm";
      const terminalInput = terminal.appendChild(document.createElement("textarea"));
      try {
        for (const action of ["terminal.copy", "terminal.paste", "terminal.clear"] as const) {
          const chord = app.keymap.chords(action)[0] ?? "";
          const parts = chord.split("+");
          const press = (target: HTMLElement) => {
            const event = new KeyboardEvent("keydown", {
              key: parts.at(-1) ?? "",
              code: `Key${(parts.at(-1) ?? "").toUpperCase()}`,
              ctrlKey: parts.includes("ctrl"),
              metaKey: parts.includes("meta"),
              shiftKey: parts.includes("shift"),
              altKey: parts.includes("alt"),
              bubbles: true,
              cancelable: true,
            });
            let handled = false;
            const listen = (seen: Event) => {
              if (seen instanceof KeyboardEvent) handled = app.handleKey(seen);
            };
            target.addEventListener("keydown", listen, { once: true });
            target.dispatchEvent(event);
            return { handled, prevented: event.defaultPrevented };
          };
          // In the field the key is the field's: its own copy or paste, never the scrollback's clear.
          expect({ action, ...press(field) }).toEqual({ action, handled: false, prevented: false });
          // In the terminal it is the app's.
          expect({ action, handled: press(terminalInput).handled }).toEqual({
            action,
            handled: true,
          });
        }
      } finally {
        field.remove();
        terminal.remove();
      }
    },
  );

  it("shows a project load failure while other commands stay visible", async () => {
    const app = bare(false, "test", {
      ...fakeProjects({ home: "/home/me" }),
      list: () => Promise.reject(new Error("offline")),
    });
    await app.projects.load();
    app.setPaletteOpen(true);
    const view = await render(<Palette shell={app} />);
    await expect
      .element(view.getByRole("status"))
      .toHaveTextContent("Saved projects could not be loaded.");
    await expect.element(view.getByRole("option", { name: /^New local terminal/u })).toBeVisible();
  });

  it("keeps the five latest commands in Recent", async () => {
    const app = bare();
    const labels = ["One", "Two", "Three", "Four", "Five", "Six"].map((label) => `Sample ${label}`);
    for (const label of labels) app.commands.register(stub(label));
    const view = await render(
      <>
        <button type="button" onClick={() => app.setPaletteOpen(true)}>
          Open palette
        </button>
        <Palette shell={app} />
      </>,
    );
    const opener = view.getByRole("button", { name: "Open palette" });
    const search = view.getByRole("combobox", { name: "Search commands" });
    for (const label of labels) {
      // oxlint-disable-next-line no-await-in-loop -- run commands in the order they become recent
      await opener.click();
      // oxlint-disable-next-line no-await-in-loop -- type into the open palette
      await search.fill(label);
      // oxlint-disable-next-line no-await-in-loop -- each command closes the palette
      await userEvent.keyboard("{Enter}");
    }
    await opener.click();
    const recent = view.getByRole("group", { name: "Recent" }).getByRole("option");
    await expect.element(recent.first()).toHaveTextContent("Sample Six");
    expect(recent.elements().map((option) => option.textContent)).toEqual(
      labels.slice(1).toReversed(),
    );
  });

  it("gives every command a label, and lists the host commands under Host tools", () => {
    const app = bare();
    for (const command of app.commands.list()) expect(command.label.length).toBeGreaterThan(0);
    const hostTools = app.commands
      .list()
      .filter((c) => c.group === "Host tools")
      .map((c) => c.id);
    expect(hostTools).toEqual(
      expect.arrayContaining([
        "vault.open",
        "history.open",
        "forwards.open",
        "files.open",
        "snippets.open",
        "serial.open",
        "recordings.open",
      ]),
    );
    expect(app.commands.list().find((c) => c.id === "sync.open")?.group).toBe("Settings");
  });

  it("opens captured lines in the inspector through the command", () => {
    const app = bare();
    expect(app.commands.run("captures.open")).toEqual({ status: "ran" });
    expect(app.getState().capturesOpen).toBe(true);
    app.terminalTools.closeCaptures();
    expect(app.getState().capturesOpen).toBe(false);
    expect(app.serialPicker.getSnapshot()).toBe(false);
  });

  it("does not open a dialog whose backend this window lacks, and says why", () => {
    const app = bare();
    expect(app.commands.run("sync.open")).toEqual({
      status: "unavailable",
      reason: "Sync is not available in this window",
    });
    expect(app.settings.controller.request).toBeUndefined();
    expect(app.commands.run("serial.open").status).toBe("unavailable");
    expect(app.serialPicker.getSnapshot()).toBe(false);
  });

  it("does not act on a tab that is not there", () => {
    const app = bare();
    expect(app.commands.run("tab.close")).toEqual({
      status: "unavailable",
      reason: "No tab is open",
    });
    expect(app.commands.run("pane.splitRight").status).toBe("unavailable");
    expect(app.workspace.getSnapshot().tabs).toHaveLength(0);
    expect(app.commands.run("tab.new")).toEqual({ status: "ran" });
    expect(app.workspace.getSnapshot().tabs).toHaveLength(1);
    expect(app.commands.run("pane.splitRight")).toEqual({ status: "ran" });
  });

  it("finds in no terminal while the open file covers it", () => {
    const app = bare();
    app.commands.run("tab.new");
    expect(app.commands.unavailableReason("terminal.find")).toBeUndefined();
    const uncover = app.coverWorkArea(() => true);
    expect(app.commands.unavailableReason("terminal.find")).toBe(
      "The open file covers the terminal",
    );
    uncover();
    expect(app.commands.unavailableReason("terminal.find")).toBeUndefined();
  });

  it("requires a split tab to switch between maximised and restored panes", () => {
    const app = bare();
    const id = "pane.maximize";
    expect(app.commands.unavailableReason(id)).toBe("No tab is open");
    app.commands.run("tab.new");
    expect(app.commands.unavailableReason(id)).toBe("Split the tab into panes first");
    app.workspace.split("row");
    expect(app.commands.unavailableReason(id)).toBeUndefined();
    expect(app.commands.get(id)?.label).toBe("Maximise pane");
    app.commands.run(id);
    expect(app.commands.get(id)?.label).toBe("Restore panes");
    app.commands.run(id);
    expect(app.commands.get(id)?.label).toBe("Maximise pane");
  });

  it("lists distinct import destinations and keeps the startup preference searchable", () => {
    const app = bare();
    const commands = paletteCommands(app, "all", [], [], [], new Map(), []);
    const ids = (query: string) =>
      groupCommands(commands, query, []).flatMap((group) =>
        group.rows.map((row) => row.command.id),
      );
    expect(ids("import").filter((id) => id.startsWith("hosts.import"))).toHaveLength(4);
    expect(
      ids("PuTTY")
        .filter((id) => id.startsWith("hosts.import"))
        .toSorted(),
    ).toEqual(["hosts.importCsv", "hosts.importPuttyExport"]);
    for (const alias of ["CSV", "MobaXterm", "PuTTY"])
      expect(ids(alias)).toContain("hosts.importCsv");
    expect(ids("")).not.toContain("updates.auto");
    expect(ids("update")).toContain("updates.auto");
    expect(app.commands.get("recording.toggle")?.label).toBe("Start recording");
  });

  it.each(["Linux", "Windows", "Macintosh"])(
    "leaves pane focus keys alone at edges and during composition on %s",
    (platform) => {
      const app = bare(false, platform);
      app.commands.run("tab.new");
      const press = (key: string, isComposing = false) => {
        const event = new KeyboardEvent("keydown", {
          key,
          code: key,
          altKey: true,
          metaKey: platform === "Macintosh",
          isComposing,
          cancelable: true,
        });
        const handled = app.handleKey(event);
        expect(event.defaultPrevented).toBe(handled);
        return handled;
      };
      for (const key of ["ArrowUp", "ArrowDown", "ArrowRight", "ArrowLeft"])
        expect(press(key)).toBe(false);
      app.commands.run("pane.splitRight");
      expect(press("ArrowLeft", true)).toBe(false);
      expect(press("ArrowLeft")).toBe(true);
      expect(press("ArrowLeft")).toBe(false);
      expect(press("ArrowRight")).toBe(true);
    },
  );

  it("says why a file view needs a saved host", () => {
    const app = bare();
    app.commands.run("tab.new");
    expect(app.commands.unavailableReason("files.open")).toMatch(/not available/u);
  });

  it("tells the app menu's three entries apart, and Open start screen opens Start", () => {
    const app = bare();
    expect(app.commands.get("app.startScreen")?.label).toBe("Open start screen");
    expect(app.commands.run("app.startScreen")).toEqual({ status: "ran" });
    expect(app.start.getSnapshot().open).toBe(true);
    expect(app.commands.get("app.settings")?.label).toBe("Settings");
    expect(app.commands.get("app.quit")?.label).toBe("Quit Tauminus");
  });

  it("routes shifted plus to application zoom once outside fields and IME", () => {
    const app = bare(true);
    const zoom = vi.spyOn(app.settings, "zoomApplication").mockResolvedValue(undefined);
    const press = (target: HTMLElement, isComposing = false) => {
      const event = new KeyboardEvent("keydown", {
        key: "+",
        code: "Equal",
        ctrlKey: true,
        shiftKey: true,
        cancelable: true,
        isComposing,
      });
      target.addEventListener("keydown", () => app.handleKey(event), { once: true });
      target.dispatchEvent(event);
      return event.defaultPrevented;
    };
    const input = document.createElement("textarea");
    expect(press(input)).toBe(false);
    input.className = "xterm";
    expect(press(input, true)).toBe(false);
    expect(press(input)).toBe(true);
    expect(zoom).toHaveBeenCalledExactlyOnceWith(1);
  });

  it("Settings opens through the registry, leaves Ctrl+comma free and reports a missing store", () => {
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
    expect(app.handleKey(key)).toBe(false);
    expect(key.defaultPrevented).toBe(false);
    expect(app.settings.controller.request).toBeUndefined();
  });

  it("applies the stored appearance at start and keeps no theme command", async () => {
    const client = fakeSettings();
    await client.set("appearance.theme", "dark");
    await client.set("appearance.density", "compact");
    const root = document.documentElement;
    const app = new Workbench({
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
