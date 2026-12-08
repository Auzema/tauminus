// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Events of a control client that was detached reach the tab after a
// replacement attached. Every ordering of the old client's end, the new
// attach, and a topology event from each client, up to five steps, is checked
// against a rule written apart from the code: an event is applied only while
// the client that sent it is the record's own.

import { afterEach, describe, expect, it } from "vitest";

import type { PaneId } from "@/features/workspace/layout.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { RuntimeClient, RuntimeEvents, SessionKeyView } from "@/ipc/index.ts";

import { Workbench } from "@/app/workbench.ts";

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

const KEY: SessionKeyView = { instance: "tmux:4242:1700000000", runtimeId: "$9" };
const WINDOWS = [0, 1, 2, 3, 4, 5].map((n) => ({ window: n, pane: n + 1, name: `w${n}` }));

const client: RuntimeClient = {
  newWindow: async () => undefined,
  detach: async () => undefined,
  windowsPage: async () => ({ total: 0, matched: 0, windows: [] }),
  resolveWindow: async (_control, window) => ({ window, pane: window + 1, name: `w${window}` }),
  end: async () => "requested",
};

type Step = "oldEnd" | "newAttach" | "oldTopology" | "newTopology";
const STEPS: Step[] = ["oldEnd", "newAttach", "oldTopology", "newTopology"];

/** The rule: what the tab holds after each step. */
interface Model {
  /** The control the record holds, if it holds one. */
  current: number | undefined;
  attached: boolean;
  name: string;
  ignored: number;
  panes: number;
}

async function start() {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "work", address: "events.test" });
  const app = new Workbench({
    sessions: fakeSessions,
    runtime: client,
    hosts,
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(app);
  await app.hosts.load();
  const host = app.hosts.getSnapshot().view.hosts[0]!;
  app.tabs.attachRuntimeSession(host.id, KEY, 1_700_000_100);
  const tab = app.workspace.activeTab!;
  const pane: PaneId = tab.focused;
  const spec = app.workspace.terminal(pane)!.spec;
  if (spec.kind !== "runtime") throw new Error("a runtime pane");
  // The first client attaches, then the person detaches it: its key is free
  // and its end is still on its way.
  const old = app.runtimeTabs.events(pane, spec);
  old.attached({
    path: "control",
    key: KEY,
    witness: 1_700_000_100,
    control: 1,
    windows: WINDOWS,
    total: WINDOWS.length,
  });
  void app.runtimeTabs.detach(pane);
  return { app, host, pane, spec, old, tabId: tab.id };
}

const rename = (events: RuntimeEvents, name: string) =>
  events.topology({ kind: "renamed", window: 1, name });

const label = (steps: readonly Step[]) => steps.join(" > ");

async function run(steps: readonly Step[]) {
  const { app, pane, spec, old, tabId } = await start();
  const model: Model = { current: 1, attached: false, name: "w1", ignored: 0, panes: 1 };
  let fresh: RuntimeEvents | undefined;
  const bar = () => app.runtimeTabs.getBars().get(tabId);
  const wrong: string[] = [];
  for (const step of steps) {
    switch (step) {
      case "oldEnd":
        old.topology({ kind: "ended", reason: null, lost: false });
        if (model.current === 1) model.current = undefined;
        else model.ignored += 1;
        break;
      case "newAttach": {
        if (model.attached) break;
        app.runtimeTabs.attachAgain(pane);
        const next = app.workspace.activeTab!.focused;
        fresh = app.runtimeTabs.events(next, { ...spec, key: KEY });
        fresh.attached({
          path: "control",
          key: KEY,
          witness: 1_700_000_100,
          control: 2,
          windows: WINDOWS,
          total: WINDOWS.length,
        });
        model.attached = true;
        model.current = 2;
        // The new client lists the windows afresh.
        model.name = "w1";
        model.panes += 1;
        break;
      }
      case "oldTopology":
        rename(old, "from-old");
        if (model.current === 1) model.name = "from-old";
        else model.ignored += 1;
        break;
      case "newTopology":
        if (!fresh) break;
        rename(fresh, "from-new");
        if (model.current === 2) model.name = "from-new";
        else model.ignored += 1;
        break;
      default:
        break;
    }
    const seen = app.runtimeTabs.focused();
    const control = seen?.kind === "control" ? seen.control : undefined;
    const where = `${label(steps)}, after ${step}`;
    const name = bar()?.windows.find((w) => w.window === 1)?.name;
    // The names of what differs from the rule, not a bare mismatch.
    if (control !== model.current)
      wrong.push(`${where}: control ${control}, rule ${model.current}`);
    if (app.runtimeTabs.staleEvents.length !== model.ignored) {
      wrong.push(`${where}: ${app.runtimeTabs.staleEvents.length} ignored, rule ${model.ignored}`);
    }
    // No attach nobody asked for: the panes are the ones the steps made.
    if (app.workspace.paneCount !== model.panes) {
      wrong.push(`${where}: ${app.workspace.paneCount} panes, rule ${model.panes}`);
    }
    if (model.current !== undefined && name !== model.name) {
      wrong.push(`${where}: window 1 is ${name}, rule ${model.name}`);
    }
  }
  expect(wrong).toEqual([]);
}

describe("events of a detached control client after a replacement attached", () => {
  it("are applied only to the client the record holds, over every ordering up to five steps", async () => {
    let frontier: Step[][] = [[]];
    let checked = 0;
    for (let length = 1; length <= 5; length += 1) {
      const next: Step[][] = [];
      for (const prefix of frontier) {
        for (const step of STEPS) {
          const steps = [...prefix, step];
          // oxlint-disable-next-line no-await-in-loop -- one sequence at a time
          await run(steps);
          checked += 1;
          next.push(steps);
        }
      }
      frontier = next;
    }
    expect(checked).toBe(4 + 16 + 64 + 256 + 1024);
  }, 600_000);

  it("ignores the old end after the replacement runs, and says so", async () => {
    const { app, pane, spec, old } = await start();
    app.runtimeTabs.attachAgain(pane);
    const next = app.workspace.activeTab!.focused;
    const fresh = app.runtimeTabs.events(next, { ...spec, key: KEY });
    fresh.attached({
      path: "control",
      key: KEY,
      witness: 1_700_000_100,
      control: 2,
      windows: WINDOWS,
      total: WINDOWS.length,
    });
    const panes = app.workspace.paneCount;
    old.topology({ kind: "ended", reason: null, lost: true });
    expect(app.runtimeTabs.focused()).toEqual({ kind: "control", control: 2 });
    expect(app.workspace.paneCount).toBe(panes);
    expect(app.runtimeTabs.staleEvents).toHaveLength(1);
    expect(app.runtimeTabs.staleEvents[0]).toContain("ended of control 1");
  });
});
