// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { TabNames, type TitledTerminal, dedupeNames } from "./tab-names.ts";
import { HOME_TERMINAL, type Placement, Workspace } from "./workspace.ts";

class Titled implements TitledTerminal {
  title = "";
  readonly defaultTitle: string;
  #listeners = new Set<() => void>();

  constructor(defaultTitle: string) {
    this.defaultTitle = defaultTitle;
  }

  getStatus() {
    return { kind: "running" };
  }

  subscribe(listener: () => void) {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  }

  get listeners(): number {
    return this.#listeners.size;
  }

  focus() {}

  dispose() {}

  setTitle(title: string) {
    this.title = title;
    for (const listener of this.#listeners) listener();
  }
}

const API: Placement = { host: null, project: "api", kind: "terminal" };

function setup(agentKey?: (terminal: Titled) => string | null | undefined) {
  const made: Titled[] = [];
  const workspace = new Workspace<Titled, string>((_, spec) => {
    const terminal = new Titled(spec ?? "Terminal");
    made.push(terminal);
    return terminal;
  });
  const names = new TabNames(workspace, agentKey);
  const ids = () => workspace.getSnapshot().tabs.map((t) => t.id);
  const shown = () => ids().map((id) => names.nameOf(id));
  return { workspace, names, made, ids, shown };
}

describe("dedupeNames", () => {
  it("numbers repeats from 2 the way terminals do", () => {
    expect(dedupeNames(["pwsh", "pwsh", "pwsh"])).toEqual(["pwsh", "pwsh (2)", "pwsh (3)"]);
    expect(dedupeNames(["bash", "pwsh", "bash"])).toEqual(["bash", "pwsh", "bash (2)"]);
  });

  it("skips a number another tab already uses as its name", () => {
    expect(dedupeNames(["pwsh", "pwsh (2)", "pwsh"])).toEqual(["pwsh", "pwsh (2)", "pwsh (3)"]);
    expect(dedupeNames(["a", "a", "a (2)"])).toEqual(["a", "a (3)", "a (2)"]);
  });

  it("numbers a repeat of a numbered name from its base, as the reference does", () => {
    expect(dedupeNames(["pwsh (2)", "pwsh (2)"])).toEqual(["pwsh (2)", "pwsh (3)"]);
    expect(dedupeNames(["pwsh", "pwsh (2)", "pwsh (2)"])).toEqual(["pwsh", "pwsh (2)", "pwsh (3)"]);
    // Only a trailing " (n)" is a number the strip put there.
    expect(dedupeNames(["v(2)", "v(2)"])).toEqual(["v(2)", "v(2) (2)"]);
  });

  it("keeps every name unique for many repeats in linear steps", () => {
    const names = dedupeNames(Array.from({ length: 2000 }, () => "pwsh"));
    expect(new Set(names).size).toBe(2000);
    expect(names.at(-1)).toBe("pwsh (2000)");
  });
});

describe("TabNames", () => {
  it("numbers agent titles per strip and keeps each tab's explicit name when its panes move", () => {
    const { workspace, names, made, ids } = setup((terminal) => terminal.defaultTitle);
    const place = { ...HOME_TERMINAL, kind: "agent" } as const;
    workspace.newTab(place, "agent-a");
    workspace.newTab(place, "agent-b");
    workspace.newTab({ ...place, project: "api" }, "agent-c");
    made.forEach((terminal) => terminal.setTitle("claude"));
    const agentNames = () => Object.fromEntries(names.getAgentNames());
    expect(agentNames()).toEqual({
      "agent-a": "claude",
      "agent-b": "claude (2)",
      "agent-c": "claude",
    });

    const [first, second] = ids();
    workspace.renameTab(first!, "Release");
    workspace.renameTab(second!, "Review");
    expect(workspace.mergeTab(second!, first!, "row").ok).toBe(true);
    expect(agentNames()).toEqual({
      "agent-a": "Release",
      "agent-b": "Review",
      "agent-c": "claude",
    });
    workspace.renameTab(first!, "Ship");
    expect(agentNames()).toEqual({ "agent-a": "Ship", "agent-b": "Review", "agent-c": "claude" });
  });

  it("names tabs by the name given, else the title, else what runs, numbering repeats per strip", () => {
    const { workspace, made, ids, shown } = setup();
    workspace.newTab(HOME_TERMINAL, "pwsh");
    workspace.newTab(HOME_TERMINAL, "pwsh");
    workspace.newTab(HOME_TERMINAL, "pwsh");
    // Another project's strip numbers its own repeats.
    workspace.newTab(API, "pwsh");
    expect(shown()).toEqual(["pwsh", "pwsh (2)", "pwsh (3)", "pwsh"]);

    made[1]!.setTitle("vim notes.md");
    expect(shown()).toEqual(["pwsh", "vim notes.md", "pwsh (2)", "pwsh"]);

    workspace.renameTab(ids()[0]!, "build");
    expect(shown()).toEqual(["build", "vim notes.md", "pwsh", "pwsh"]);
  });

  it("notifies only when a shown name changes, and stops watching closed tabs", () => {
    const { workspace, names, made, ids } = setup();
    workspace.newTab(HOME_TERMINAL, "pwsh");
    workspace.newTab(HOME_TERMINAL, "pwsh");
    let calls = 0;
    names.subscribe(() => (calls += 1));
    const before = names.getSnapshot();
    workspace.activateTab(ids()[0]!);
    expect(calls).toBe(0);
    expect(names.getSnapshot()).toBe(before);

    made[1]!.setTitle("top");
    expect(calls).toBe(1);
    // The workspace watches each terminal too: one listener is its own.
    expect(made[1]!.listeners).toBe(2);
    workspace.closeTab(ids()[1]!);
    expect(made[1]!.listeners).toBe(0);
    expect(names.nameOf("gone")).toBe("");
    names.dispose();
    expect(made[0]!.listeners).toBe(1);
  });
});
