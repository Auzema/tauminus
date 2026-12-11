// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What each tab is called where it shows: the strip and the host tree. A
// tab takes the name the user gave it, else its focused pane's title, else
// what the pane runs. Tabs of one strip with the same name are told apart
// the way terminals do: "pwsh", "pwsh (2)", "pwsh (3)" (spec 7.1).

import type { PaneTerminal, Tab, Workspace } from "./workspace.ts";
import { paneIds } from "./layout.ts";

/** What a tab's name is read from: its focused pane's terminal. */
export interface TitledTerminal extends PaneTerminal {
  readonly title: string;
  readonly defaultTitle: string;
}

/** A number the strip put after a name, which a repeat does not count again. */
const NUMBERED = / \(\d+\)$/u;

/**
 * `names` with each repeat numbered from 2 in order: "pwsh", "pwsh (2)".
 * A repeat is numbered from its name without such a number, so a second
 * "pwsh (2)" becomes "pwsh (3)". A number already taken by another name,
 * such as a tab the user named "pwsh (2)", is skipped. O(n) expected for n
 * names: each base's counter only moves forward, so the skips over all
 * bases add up to at most n.
 */
export function dedupeNames(names: readonly string[]): string[] {
  const taken = new Set(names);
  const seen = new Set<string>();
  const next = new Map<string, number>();
  return names.map((name) => {
    if (!seen.has(name)) {
      seen.add(name);
      return name;
    }
    const base = name.replace(NUMBERED, "");
    let n = next.get(base) ?? 2;
    let numbered = `${base} (${n})`;
    while (taken.has(numbered) || seen.has(numbered)) {
      n += 1;
      numbered = `${base} (${n})`;
    }
    next.set(base, n + 1);
    seen.add(numbered);
    return numbered;
  });
}

/** A tab's own name before repeats are numbered. */
function baseName(tab: Tab, terminal: TitledTerminal | undefined): string {
  return (
    tab.name ??
    (tab.kind === "preview"
      ? "Web preview"
      : terminal?.title || terminal?.defaultTitle || "Terminal")
  );
}

/**
 * Every tab's shown name, kept current as tabs change and programs set
 * titles. Plain agent sessions have their own numbered names within each
 * strip. Watching their terminals also picks up titles from unfocused panes.
 */
export class TabNames<T extends TitledTerminal, S> {
  readonly #workspace: Workspace<T, S>;
  readonly #listeners = new Set<() => void>();
  /** A plain agent keeps the last tab name given to it across a merge. */
  readonly #watched = new Map<
    T,
    { stop: () => void; nameTab?: string; lastTabName: string | undefined; given?: string }
  >();
  readonly #agentKey: (terminal: T) => string | null | undefined;
  #names: ReadonlyMap<string, string> = new Map();
  #agentNames: ReadonlyMap<string, string> = new Map();
  readonly #stopWorkspace: () => void;

  constructor(
    workspace: Workspace<T, S>,
    /** Null for a plain pane waiting for its key, undefined for other terminals. */
    agentKey: (terminal: T) => string | null | undefined = () => undefined,
  ) {
    this.#workspace = workspace;
    this.#agentKey = agentKey;
    this.#stopWorkspace = workspace.subscribe(() => this.#refresh());
    this.#refresh();
  }

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  /** Tab id to shown name. Replaced, never changed in place. */
  getSnapshot = (): ReadonlyMap<string, string> => this.#names;

  /** Live plain session key to its own pane's shown name. */
  getAgentNames = (): ReadonlyMap<string, string> => this.#agentNames;

  /** The name `tabId` shows, or "" for a tab that is gone. */
  nameOf(tabId: string): string {
    return this.#names.get(tabId) ?? "";
  }

  dispose(): void {
    this.#stopWorkspace();
    for (const { stop } of this.#watched.values()) stop();
    this.#watched.clear();
    this.#listeners.clear();
  }

  #refresh(): void {
    const { tabs } = this.#workspace.getSnapshot();
    const groups = new Map<string, Tab[]>();
    for (const tab of tabs) {
      const key = this.#workspace.groupKey(tab);
      const group = groups.get(key);
      if (group) group.push(tab);
      else groups.set(key, [tab]);
    }
    const names = new Map<string, string>();
    const agentNames = new Map<string, string>();
    const open = new Set<T>();
    for (const group of groups.values()) {
      const shown = dedupeNames(
        group.map((tab) => baseName(tab, this.#workspace.terminal(tab.focused))),
      );
      group.forEach((tab, i) => names.set(tab.id, shown[i] ?? ""));
      const agents = group.flatMap((tab) => this.#watch(tab, open));
      const numbered = dedupeNames(agents.map((agent) => agent.name));
      agents.forEach((agent, i) => agentNames.set(agent.key, numbered[i]!));
    }
    for (const [terminal, watch] of this.#watched) {
      if (open.has(terminal)) continue;
      watch.stop();
      this.#watched.delete(terminal);
    }
    const tabsChanged = !sameNames(names, this.#names);
    const agentsChanged = !sameNames(agentNames, this.#agentNames);
    if (!tabsChanged && !agentsChanged) return;
    if (tabsChanged) this.#names = names;
    if (agentsChanged) this.#agentNames = agentNames;
    for (const listener of this.#listeners) listener();
  }

  #watch(tab: Tab, open: Set<T>): { key: string; name: string }[] {
    const agents: { key: string; name: string }[] = [];
    let firstAgent = true;
    for (const pane of paneIds(tab.root)) {
      const terminal = this.#workspace.terminal(pane);
      if (!terminal) continue;
      const key = this.#agentKey(terminal);
      if (key === undefined && pane !== tab.focused) continue;
      open.add(terminal);
      let watch = this.#watched.get(terminal);
      if (!watch) {
        watch = { stop: terminal.subscribe(() => this.#refresh()), lastTabName: tab.name };
        if (key !== undefined && firstAgent && tab.kind === "agent") watch.nameTab = tab.id;
        this.#watched.set(terminal, watch);
      }
      if (key === undefined) continue;
      firstAgent = false;
      // A subsequent rename of a sole pane's tab belongs to that session, even after a move.
      if (tab.root.kind === "pane" && tab.name !== undefined && tab.name !== watch.lastTabName)
        watch.nameTab = tab.id;
      watch.lastTabName = tab.name;
      if (watch.nameTab === tab.id) {
        if (tab.name === undefined) delete watch.given;
        else watch.given = tab.name;
      }
      if (key !== null) {
        const name =
          this.#workspace.paneName(pane) ??
          watch.given ??
          (terminal.title || terminal.defaultTitle);
        agents.push({ key, name });
      }
    }
    return agents;
  }
}

function sameNames(a: ReadonlyMap<string, string>, b: ReadonlyMap<string, string>): boolean {
  if (a.size !== b.size) return false;
  for (const [id, name] of a) if (b.get(id) !== name) return false;
  return true;
}
