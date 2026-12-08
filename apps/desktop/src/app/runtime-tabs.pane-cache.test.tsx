// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The pane id a bar entry holds is a copy. Another tmux client can replace the
// pane of a window and keep the window, so selecting a window asks the host
// for it by its id and attaches the pane that answers. Every ordering up to
// five steps of a pane replaced by another client, a lookup, a selection from
// the bar, a selection from a search and a selection of another window is
// checked: selecting a live window always shows its current pane.

import { afterEach, describe, expect, it } from "vitest";

import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { type RuntimeClient, type SessionKeyView, SessionCommandError } from "@/ipc/index.ts";

import { Workbench } from "@/app/workbench.ts";

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

const KEY: SessionKeyView = { instance: "tmux:4242:1700000000", runtimeId: "$9" };
const WINDOWS = [0, 1, 2, 3, 4, 5].map((n) => ({ window: n, pane: n + 11, name: `w${n}` }));

/** The host: the pane each window shows now. */
function hostOf() {
  const panes = new Map(WINDOWS.map((w) => [w.window, w.pane]));
  const client: RuntimeClient = {
    newWindow: async () => undefined,
    detach: async () => undefined,
    end: async () => "requested",
    windowsPage: async () => ({
      total: panes.size,
      matched: panes.size,
      windows: [...panes].map(([window, pane]) => ({ window, pane, name: `w${window}` })),
    }),
    resolveWindow: async (_control, window) => {
      const pane = panes.get(window);
      if (pane === undefined) {
        throw new SessionCommandError({ code: "window_gone", message: "gone" });
      }
      return { window, pane, name: `w${window}` };
    },
  };
  return { panes, client };
}

async function start() {
  const { panes, client } = hostOf();
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "work", address: "cache.test" });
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
  const spec = app.workspace.terminal(tab.focused)!.spec;
  if (spec.kind !== "runtime") throw new Error("a runtime pane");
  app.runtimeTabs.events(tab.focused, spec).attached({
    path: "control",
    key: KEY,
    witness: 1_700_000_100,
    control: 1,
    windows: WINDOWS,
    total: WINDOWS.length,
  });
  return { app, panes, tabId: tab.id };
}

type Step = "replace" | "lookup" | "selectBar" | "selectSearch" | "selectOther";
const STEPS: Step[] = ["replace", "lookup", "selectBar", "selectSearch", "selectOther"];

/** The pane the focused terminal of the tab was made to attach. */
function attached(app: Workbench): { window: number | undefined; pane: number | undefined } {
  const spec = app.workspace.terminal(app.workspace.activeTab!.focused)?.spec;
  return spec?.kind === "runtime"
    ? { window: spec.window, pane: spec.pane }
    : { window: undefined, pane: undefined };
}

async function run(steps: readonly Step[]) {
  const { app, panes, tabId } = await start();
  const wrong: string[] = [];
  let replacements = 0;
  for (const step of steps) {
    const where = `${steps.join(" > ")}, after ${step}`;
    switch (step) {
      case "replace":
        replacements += 1;
        panes.set(5, 100 + replacements);
        break;
      case "lookup":
        // A lookup by window id: the host answers, and nothing is shown.
        // oxlint-disable-next-line no-await-in-loop -- one step at a time
        await app.runtimeTabs.windowsPage(tabId, "", 0, 10);
        break;
      case "selectBar":
      case "selectSearch": {
        const choose =
          step === "selectBar"
            ? () => app.runtimeTabs.switchWindow(tabId, 5)
            : () => app.runtimeTabs.showWindow(tabId, { window: 5 });
        // oxlint-disable-next-line no-await-in-loop -- one step at a time
        const done = await choose();
        const now = attached(app);
        if (done !== "shown") wrong.push(`${where}: ${done}`);
        else if (now.window !== 5 || now.pane !== panes.get(5)) {
          wrong.push(
            `${where}: shows pane ${now.pane} of window ${now.window}, the host has ${panes.get(5)}`,
          );
        }
        break;
      }
      case "selectOther": {
        // oxlint-disable-next-line no-await-in-loop -- one step at a time
        await app.runtimeTabs.switchWindow(tabId, 0);
        const now = attached(app);
        // The pane that opened the client has no window of its own: it shows
        // window 0 until another is chosen.
        const bar = app.runtimeTabs.getBars().get(tabId);
        if (bar?.active !== 0 || (now.window !== undefined && now.window !== 0)) {
          wrong.push(`${where}: window 0 not shown`);
        }
        if (now.window === 0 && now.pane !== panes.get(0)) {
          wrong.push(`${where}: stale pane of window 0`);
        }
        break;
      }
      default:
        break;
    }
  }
  expect(wrong).toEqual([]);
}

describe("a bar entry's pane is never the one attached", () => {
  it("shows the current pane of a live window over every ordering up to five steps", async () => {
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
    expect(checked).toBe(5 + 25 + 125 + 625 + 3125);
  }, 600_000);

  it("drops the entry of a window that closed, and says it is gone", async () => {
    const { app, panes, tabId } = await start();
    panes.delete(3);
    expect(await app.runtimeTabs.switchWindow(tabId, 3)).toBe("gone");
    expect(
      app.runtimeTabs
        .getBars()
        .get(tabId)
        ?.windows.some((w) => w.window === 3),
    ).toBe(false);
  });
});
