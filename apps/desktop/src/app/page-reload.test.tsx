// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";

import "@/app/styles.css";
import { Workbench } from "@/app/workbench.ts";
import { closeImpact } from "@/features/workspace/close-tab.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeLifecycle } from "@/ipc/fake-lifecycle.ts";
import { fakeRecordings } from "@/ipc/fake-recordings.ts";
import { fakeSnippets } from "@/ipc/fake-snippets.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import {
  type LiveSessionView,
  type SessionClient,
  SessionCommandError,
  type SessionEvents,
  type SessionSpec,
  type TerminalSession,
} from "@/ipc/index.ts";

const SIZE = { cols: 80, rows: 24 };
const encoder = new TextEncoder();

interface Running {
  view: LiveSessionView;
  spec: SessionSpec | undefined;
  /** The title its output set. */
  title: string | null;
  /** Everything it printed, or its last whole screen. */
  screen: string;
  at: number;
  viewer: SessionEvents | undefined;
  attaches: number;
}

/** The backend, which outlives its pages. */
class Backend {
  readonly sessions = new Map<string, Running>();
  started = 0;
  /** What reading the list fails with. */
  listError: unknown;
  /** What showing a session fails with. */
  attachError: unknown;
  /** Their holders cannot be reached now. */
  away = false;

  /** A session as an earlier page left it. */
  run(part: Partial<LiveSessionView> = {}, spec?: SessionSpec): Running {
    this.started += 1;
    const id = this.started.toString(16).padStart(32, "0");
    const one: Running = {
      view: {
        id,
        kind: "local",
        hostId: null,
        outlives: false,
        runsAgent: false,
        agent: null,
        end: null,
        seen: false,
        ...part,
      },
      spec,
      title: null,
      screen: "",
      at: 0,
      viewer: undefined,
      attaches: 0,
    };
    this.sessions.set(id, one);
    return one;
  }

  /** Prints `text`; a full-screen program draws its whole screen each time. */
  print(one: Running, text: string, whole = false): void {
    const data = encoder.encode(text);
    one.screen = whole ? text : one.screen + text;
    one.viewer?.onOutput(data, undefined, one.at);
    one.at += data.byteLength;
  }

  /** The commands as one page has them; `gone` is that page reloaded. */
  page(): { client: SessionClient; gone: () => void } {
    let here = true;
    const shown = (one: Running, events: SessionEvents): TerminalSession => {
      one.viewer = events;
      return {
        id: one.view.id,
        write: async () => {},
        writeBytes: async () => {},
        resize: async () => {},
        acknowledge: async () => {},
        close: async () => {
          if (here) this.sessions.delete(one.view.id);
        },
      };
    };
    const client: SessionClient = {
      open: async (spec, _size, events) => shown(this.run({}, spec), events),
      attach: async (id, events) => {
        if (this.attachError) throw this.attachError;
        const one = this.sessions.get(id);
        if (!one) throw new SessionCommandError({ code: "not_found", message: "no session" });
        one.attaches += 1;
        const session = shown(one, events);
        if (one.view.outlives) events.onAnswered?.();
        events.onGrid?.(SIZE);
        events.onAttached?.({
          size: SIZE,
          at: one.at,
          inputEpoch: 0,
          shell: {
            title: one.title,
            folder: null,
            program: null,
            firstFolder: null,
            prompted: false,
            numbered: 0,
            marks: [],
          },
        });
        events.onScreenSnapshot?.(SIZE, one.screen, [], one.at);
        const { end } = one.view;
        if (end) events.onExit(end.exitCode, end.lost, 0);
        if (this.away) events.onAway?.(true);
        return session;
      },
      list: async () => {
        if (this.listError) throw this.listError;
        return [...this.sessions.values()].map((one) => one.view);
      },
      end: async (id) => {
        if (here) this.sessions.delete(id);
      },
    };
    return {
      client,
      gone: () => {
        here = false;
        for (const one of this.sessions.values()) one.viewer = undefined;
      },
    };
  }
}

const open: { app: Workbench; gone: () => void }[] = [];
afterEach(() => {
  for (const { app, gone } of open.splice(0)) {
    gone();
    app.dispose();
  }
});

/** Loads the app's page, as after a reload if one was there. */
async function load(
  backend: Backend,
  store: ReturnType<typeof fakeWorkspace>,
  restore = true,
  more: Partial<ConstructorParameters<typeof Workbench>[0]> = {},
): Promise<Workbench> {
  for (const { app, gone } of open.splice(0)) {
    // The view goes with no word to the backend but the saves it had sent.
    gone();
    app.dispose();
  }
  const { client, gone } = backend.page();
  const app = new Workbench({
    sessions: client,
    hosts: fakeHosts(),
    vault: fakeVault(),
    snippets: fakeSnippets(() => []),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
    ...more,
  });
  open.push({ app, gone });
  await app.savedWorkspaces.restoreWorkspace(store, restore);
  return app;
}

function terminals(app: Workbench) {
  return app.workspace
    .getSnapshot()
    .tabs.flatMap((tab) => (tab.root ? paneIds(tab.root) : []))
    .map((id) => app.workspace.terminal(id)!);
}

function lines(terminal: ReturnType<typeof terminals>[number]): string[] {
  const { active } = terminal.terminal.buffer;
  const all: string[] = [];
  for (let y = 0; y < active.length; y += 1)
    all.push(active.getLine(y)?.translateToString(true) ?? "");
  while (all.at(-1) === "") all.pop();
  return all;
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("a page that loads while sessions run", () => {
  it("keeps each split's session through a hundred reloads under output", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const counting = backend.run();
    const drawing = backend.run();
    let app = await load(backend, store);
    expect(terminals(app).map((one) => one.keptSession)).toEqual([
      counting.view.id,
      drawing.view.id,
    ]);
    const first = app.workspace.getSnapshot().tabs[0]!.id;
    app.workspace.activateTab(first);
    app.workspace.renameTab(first, "count");
    await settle();
    let count = 0;
    let frame = 0;
    const step = () => {
      count += 1;
      backend.print(counting, `${count === 1 ? "" : "\r\n"}line ${count}`);
      frame += 1;
      backend.print(drawing, `\x1b[?1049h\x1b[2J\x1b[HFRAME ${frame}\x1b[24;70Hend`, true);
    };
    for (let reload = 0; reload < 100; reload += 1) {
      step();
      // oxlint-disable-next-line no-await-in-loop -- one page after another
      app = await load(backend, store);
      step();
    }
    expect(backend.started).toBe(2);
    expect([...backend.sessions.keys()]).toEqual([counting.view.id, drawing.view.id]);
    const [one, two] = terminals(app);
    expect(terminals(app)).toHaveLength(2);
    expect(app.workspace.getSnapshot().tabs[0]!.name).toBe("count");
    const counted = Array.from({ length: count }, (_, i) => `line ${i + 1}`);
    await vi.waitFor(() => expect(lines(one!)).toEqual(counted));
    await vi.waitFor(() => expect(lines(two!)[0]).toBe(`FRAME ${frame}`));
    expect(two!.terminal.buffer.active.type).toBe("alternate");
    expect(lines(two!)[23]).toBe(`${" ".repeat(69)}end`);
  }, 60_000);

  it("opens a kept tab again when its session is gone, as after a restart", async () => {
    const store = fakeWorkspace();
    const before = new Backend();
    before.run();
    await load(before, store);
    await settle();
    // The app quit: its next run knows none of the sessions.
    const after = new Backend();
    after.started = 100;
    const app = await load(after, store);
    const [only, ...rest] = terminals(app);
    expect(rest).toEqual([]);
    expect(only!.keptSession).toBeUndefined();
    expect(only!.spec).toMatchObject({ kind: "local" });
    expect(after.sessions.size).toBe(0);
  });

  it("shows a session no tab names in a tab of its own, and closes what ended", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const agent = backend.run({
      kind: "ssh",
      hostId: "gone",
      runsAgent: true,
      agent: {
        key: { hostId: "gone", instance: "i", runtimeId: "7" },
        cli: "codex",
        project: "api",
        conversation: "thread-1",
      },
    });
    const failed = backend.run({ end: { exitCode: 2, lost: false } });
    backend.run({ end: { exitCode: 0, lost: false } });
    backend.run({ end: { exitCode: 2, lost: false }, seen: true });
    const app = await load(backend, store);
    const shown = terminals(app);
    expect(shown.map((one) => one.keptSession)).toEqual([agent.view.id, failed.view.id]);
    expect(shown[0]!.spec).toMatchObject({
      kind: "plain-agent",
      hostLabel: "Deleted host",
      project: "api",
      conversation: { id: "thread-1", cli: "codex" },
    });
    await vi.waitFor(() => expect(shown[1]!.status).toMatchObject({ kind: "exited", code: 2 }));
    expect([...backend.sessions.keys()]).toEqual([agent.view.id, failed.view.id]);
    expect(backend.started).toBe(4);
  });

  it("shows the running tabs even when a launch opens a new terminal", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const kept = backend.run();
    await load(backend, store);
    await settle();
    const app = await load(backend, store, false);
    expect(terminals(app).map((one) => one.keptSession)).toEqual([kept.view.id]);
    // Without a running session it stays a new launch.
    backend.sessions.clear();
    store.relaunch();
    const fresh = await load(backend, store, false);
    expect(fresh.start.getSnapshot().restore).toEqual({ kind: "held" });
  });

  it("opens a new terminal at launch although one of the last workspace still runs", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const kept = backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    // Its tab was never saved.
    const other = backend.run({ outlives: true });
    store.relaunch();
    const app = await load(backend, store, false);
    expect(app.start.getSnapshot().restore).toEqual({ kind: "held" });
    expect(terminals(app).map((one) => one.keptSession)).toEqual([other.view.id, undefined]);
    expect(app.workspace.activeTab?.id).toBe(app.workspace.getSnapshot().tabs[1]!.id);
    expect(kept.attaches).toBe(1);
    expect(app.hosts.getSnapshot().notice).toContain("1 terminal of the last workspace still runs");

    // The same page once more has no other terminal of its own.
    const started = backend.started;
    const again = await load(backend, store, false);
    expect(terminals(again).map((one) => one.keptSession)).toEqual([other.view.id]);
    expect(backend.started).toBe(started);

    await again.savedWorkspaces.restoreSession();
    await vi.waitFor(() => expect(kept.attaches).toBe(2));
    expect(terminals(again).map((one) => one.keptSession)).toContain(kept.view.id);
    expect(backend.started).toBe(started);
  });

  it("shows a session without a tab once the list can be read", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const kept = backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    const hidden = backend.run({ outlives: true });
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const unavailable = new SessionCommandError({ code: "unavailable", message: "It may run." });
    backend.listError = unavailable;
    backend.attachError = unavailable;
    const app = await load(backend, store);
    const [pane] = terminals(app);
    await vi.waitFor(() => expect(pane!.mayStillRun).toBe(true));
    expect(terminals(app)).toHaveLength(1);
    const shown = app.workspace.activeTab?.id;
    backend.listError = undefined;
    backend.attachError = undefined;
    pane!.retry();
    await vi.waitFor(() =>
      expect(terminals(app).map((one) => one.keptSession)).toEqual([kept.view.id, hidden.view.id]),
    );
    expect(app.workspace.activeTab?.id).toBe(shown);
    expect(backend.started).toBe(2);
  });

  it("shows a session without a tab too when the one that answers is out of reach", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    const hidden = backend.run({ outlives: true });
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const unavailable = new SessionCommandError({ code: "unavailable", message: "It may run." });
    backend.listError = unavailable;
    backend.attachError = unavailable;
    backend.away = true;
    const app = await load(backend, store);
    const [pane] = terminals(app);
    await vi.waitFor(() => expect(pane!.mayStillRun).toBe(true));
    app.savedWorkspaces.openStart();
    backend.listError = undefined;
    backend.attachError = undefined;
    pane!.retry();
    await vi.waitFor(() => expect(terminals(app)).toHaveLength(2));
    expect(pane!.status.kind).toBe("away");
    expect(terminals(app)[1]!.keptSession).toBe(hidden.view.id);
    // It came by itself, so it does not take the screen from Start.
    expect(app.start.getSnapshot().open).toBe(true);
  });

  it("shows a session without a tab after Restore session when launch could not list them", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const kept = backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    const hidden = backend.run({ outlives: true });
    store.relaunch();
    vi.spyOn(console, "warn").mockImplementation(() => {});
    backend.listError = new Error("busy");
    const app = await load(backend, store, false);
    expect(terminals(app).map((one) => one.keptSession)).toEqual([undefined]);
    backend.listError = undefined;
    await app.savedWorkspaces.restoreSession();
    await vi.waitFor(() =>
      expect(terminals(app).map((one) => one.keptSession)).toEqual([kept.view.id, hidden.view.id]),
    );
    expect(app.workspace.activeTab?.id).toBe(app.workspace.getSnapshot().tabs[0]!.id);
    await vi.waitFor(() => expect([kept.attaches, hidden.attaches]).toEqual([2, 1]));
    expect(backend.started).toBe(2);
  });

  it("shows a session without a tab once the pane it waited for is closed", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const kept = backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    const hidden = backend.run({ outlives: true });
    vi.spyOn(console, "warn").mockImplementation(() => {});
    let answer: (() => void) | undefined;
    const answered = new Promise<void>((resolve) => (answer = resolve));
    const page = backend.page.bind(backend);
    backend.page = () => {
      const made = page();
      const attach = made.client.attach!.bind(made.client);
      made.client.attach = async (...args) => {
        await answered;
        return attach(...args);
      };
      return made;
    };
    backend.listError = new Error("busy");
    const app = await load(backend, store);
    backend.listError = undefined;
    app.workspace.closeTab(app.workspace.getSnapshot().tabs[0]!.id);
    await settle();
    // The closed one still runs, and gets no tab again.
    expect(backend.sessions.has(kept.view.id)).toBe(true);
    expect(terminals(app)).toEqual([]);
    answer?.();
    await vi.waitFor(() =>
      expect(terminals(app).map((one) => one.keptSession)).toEqual([hidden.view.id]),
    );
    expect(backend.sessions.has(kept.view.id)).toBe(false);
  });

  it("does not bring back a closed tab whose session is still on its way", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const kept = [backend.run({ outlives: true }), backend.run({ outlives: true })];
    await load(backend, store);
    await settle();
    const hidden = backend.run({ outlives: true });
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const answers = new Map<string, () => void>();
    const page = backend.page.bind(backend);
    backend.page = () => {
      const made = page();
      const attach = made.client.attach!.bind(made.client);
      made.client.attach = async (...args) => {
        const id = args[0];
        if (id !== hidden.view.id) await new Promise<void>((done) => answers.set(id, done));
        return attach(...args);
      };
      return made;
    };
    backend.listError = new Error("busy");
    const app = await load(backend, store);
    backend.listError = undefined;
    await vi.waitFor(() => expect(answers.size).toBe(2));
    for (const tab of app.workspace.getSnapshot().tabs) app.workspace.closeTab(tab.id);
    // Only the first gets to its session, and ends it. The other still runs.
    answers.get(kept[0]!.view.id)!();
    await vi.waitFor(() =>
      expect(terminals(app).map((one) => one.keptSession)).toEqual([hidden.view.id]),
    );
    expect(backend.sessions.has(kept[1]!.view.id)).toBe(true);
    answers.get(kept[1]!.view.id)!();
    await vi.waitFor(() => expect(backend.sessions.has(kept[1]!.view.id)).toBe(false));
  });

  it("says so when the list still fails once the pane it waited for is closed", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const unavailable = new SessionCommandError({ code: "unavailable", message: "It may run." });
    backend.listError = unavailable;
    backend.attachError = unavailable;
    const app = await load(backend, store);
    await vi.waitFor(() => expect(terminals(app)[0]!.mayStillRun).toBe(true));
    expect(app.hosts.getSnapshot().notice ?? "").not.toContain("could not be listed");
    app.workspace.closeTab(app.workspace.getSnapshot().tabs[0]!.id);
    await vi.waitFor(() => expect(app.hosts.getSnapshot().notice).toContain("could not be listed"));
  });

  it("asks before a tab closes whose session is still on its way", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    const page = backend.page.bind(backend);
    backend.page = () => {
      const made = page();
      made.client.attach = () => new Promise(() => {});
      return made;
    };
    const app = await load(backend, store);
    const [tab] = app.workspace.getSnapshot().tabs;
    const pane = app.tabs.closingPane(tab!.focused);
    expect(closeImpact([pane])).toMatchObject({ ask: true, ends: true });
    // Nor does the question about quitting claim that it stops.
    expect(app.windowLifecycle.quitImpact()).toMatchObject({ localTabs: 0, kept: [] });
  });

  it("ends with the app only what the question named", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const held = backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    const other = backend.run({ outlives: true });
    store.relaunch();
    const lifecycle = new FakeLifecycle();
    const app = await load(backend, store, false, { lifecycle });
    const shown = terminals(app).find((one) => one.keptSession === other.view.id)!;
    await vi.waitFor(() => expect(shown.outlivesApp).toBe(true));
    app.windowLifecycle.confirmQuit(app.windowLifecycle.quitImpact().kept);
    expect(lifecycle.ended).toEqual([other.view.id]);
    expect(lifecycle.ended).not.toContain(held.view.id);
  });

  it("shows what a held workspace had running once another one takes its place", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const kept = backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    store.relaunch();
    const app = await load(backend, store, false);
    await app.savedWorkspaces.saveNamedWorkspace("other");
    const [named] = await store.listNamed();
    app.savedWorkspaces.setWorkspaceAction("open");
    await app.savedWorkspaces.openNamedWorkspace(named!.id);
    await vi.waitFor(() =>
      expect(terminals(app).filter((one) => one.keptSession === kept.view.id)).toHaveLength(1),
    );
  });

  it("opens a named workspace without waiting for its shells", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const kept = backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    store.relaunch();
    // The shell of the named workspace runs before its pane hears of it.
    let reply: (() => void) | undefined;
    const replied = new Promise<void>((resolve) => (reply = resolve));
    let slow = false;
    const page = backend.page.bind(backend);
    backend.page = () => {
      const made = page();
      const start = made.client.open.bind(made.client);
      made.client.open = async (...args) => {
        const late = slow;
        const session = await start(...args);
        if (late) await replied;
        return session;
      };
      const list = made.client.list!.bind(made.client);
      made.client.list = async () => {
        await settle();
        return list();
      };
      return made;
    };
    const app = await load(backend, store, false);
    await app.savedWorkspaces.saveNamedWorkspace("other");
    const [named] = await store.listNamed();
    app.savedWorkspaces.setWorkspaceAction("open");
    slow = true;
    expect(await app.savedWorkspaces.openNamedWorkspace(named!.id)).toBe(true);
    const host = document.body.appendChild(document.createElement("div"));
    terminals(app)[0]!.attach(host);
    await vi.waitFor(() => expect(backend.sessions.size).toBe(2));
    await settle();
    await settle();
    expect(terminals(app)).toHaveLength(1);
    reply?.();
    await vi.waitFor(() => expect(terminals(app)).toHaveLength(2));
    await settle();
    expect(terminals(app)).toHaveLength(2);
    expect(terminals(app)[1]!.keptSession).toBe(kept.view.id);
    host.remove();
  });

  it("keeps a terminal that may still run when another workspace opens", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const held = backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    let answer: (() => void) | undefined;
    const answered = new Promise<void>((resolve) => (answer = resolve));
    const page = backend.page.bind(backend);
    backend.page = () => {
      const made = page();
      made.client.attach = async () => {
        await answered;
        throw new SessionCommandError({ code: "unavailable", message: "It may run." });
      };
      return made;
    };
    const app = await load(backend, store);
    await app.savedWorkspaces.saveNamedWorkspace("other");
    const [named] = await store.listNamed();
    app.savedWorkspaces.setWorkspaceAction("open");
    await app.savedWorkspaces.openNamedWorkspace(named!.id);
    answer?.();
    await settle();
    const [retained] = app.workspace.getRetainedTerminals();
    expect(retained!.terminal.mayStillRun).toBe(true);
    // It can be brought back, and goes along to the next one as well.
    app.workspace.returnRetained(retained!.paneId);
    app.savedWorkspaces.setWorkspaceAction("open");
    await app.savedWorkspaces.openNamedWorkspace(named!.id);
    expect(
      app.workspace.getRetainedTerminals().some((one) => one.terminal.keptSession === held.view.id),
    ).toBe(true);
    expect(backend.sessions.has(held.view.id)).toBe(true);
  });

  it("looks for sessions without a tab when the panes have all answered", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const kept = backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    store.relaunch();
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const app = await load(backend, store, false);
    await app.savedWorkspaces.saveNamedWorkspace("other");
    const [named] = await store.listNamed();
    app.savedWorkspaces.setWorkspaceAction("open");
    backend.listError = new Error("busy");
    await app.savedWorkspaces.openNamedWorkspace(named!.id);
    await vi.waitFor(() => expect(app.hosts.getSnapshot().notice).toContain("could not be listed"));
    expect(terminals(app).some((one) => one.keptSession === kept.view.id)).toBe(false);
  });

  it("says so when the list cannot be read and no tab asks for a session", async () => {
    const backend = new Backend();
    backend.listError = new Error("busy");
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const app = await load(backend, fakeWorkspace());
    expect(app.hosts.getSnapshot().notice).toContain("could not be listed");
  });

  it("asks for each session by id when the list cannot be read", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const kept = backend.run();
    await load(backend, store);
    await settle();
    backend.listError = new Error("busy");
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const app = await load(backend, store);
    await vi.waitFor(() => expect(terminals(app)[0]!.status.kind).toBe("running"));
    expect(terminals(app).map((one) => one.keptSession)).toEqual([kept.view.id]);
    expect(backend.started).toBe(1);
  });

  it("gives no second tab to a shell that a pane is just opening", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    backend.run();
    backend.run();
    await load(backend, store);
    await settle();
    backend.sessions.clear();
    backend.listError = new Error("busy");
    vi.spyOn(console, "warn").mockImplementation(() => {});
    // The second shell runs before its pane hears of it.
    let reply: (() => void) | undefined;
    const replied = new Promise<void>((resolve) => (reply = resolve));
    let opened = 0;
    const page = backend.page.bind(backend);
    backend.page = () => {
      const made = page();
      const start = made.client.open.bind(made.client);
      made.client.open = async (...args) => {
        const second = (opened += 1) === 2;
        const session = await start(...args);
        if (second) await replied;
        return session;
      };
      return made;
    };
    const app = await load(backend, store);
    backend.listError = undefined;
    await vi.waitFor(() => expect(backend.sessions.size).toBe(2));
    await vi.waitFor(() => expect(terminals(app)[0]!.status.kind).toBe("running"));
    await settle();
    expect(terminals(app)).toHaveLength(2);
    // One that nobody shows still gets its tab once that is settled.
    const alone = backend.run();
    reply?.();
    await vi.waitFor(() => expect(terminals(app)).toHaveLength(3));
    const shown = terminals(app).map((one) => one.keptSession);
    expect(new Set(shown)).toEqual(new Set(backend.sessions.keys()));
    expect(shown).toContain(alone.view.id);
  });

  it("says that a closed tab's process may still run when nobody could end it", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const held = backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    let answer: (() => void) | undefined;
    const answered = new Promise<void>((resolve) => (answer = resolve));
    const page = backend.page.bind(backend);
    backend.page = () => {
      const made = page();
      made.client.attach = async () => {
        await answered;
        throw new SessionCommandError({ code: "unavailable", message: "It may run." });
      };
      made.client.end = async () => {
        throw new SessionCommandError({ code: "not_found", message: "no session" });
      };
      return made;
    };
    const app = await load(backend, store);
    const [pane] = terminals(app);
    expect(pane!.seeking).toBe(true);
    pane!.dispose();
    expect(app.hosts.getSnapshot().notice).toBeUndefined();
    answer?.();
    await vi.waitFor(() =>
      expect(app.hosts.getSnapshot().notice).toContain("its process may still run"),
    );
    expect(backend.sessions.has(held.view.id)).toBe(true);
  });

  it.each([
    { when: "typed before the broadcast was on", before: false },
    { when: "typed while it was on", before: true },
  ])("sends a key that waited only where it could go: $when", async ({ before }) => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const held = backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    let answer: (() => void) | undefined;
    const answered = new Promise<void>((resolve) => (answer = resolve));
    const written: [string, string][] = [];
    const page = backend.page.bind(backend);
    const noting = (session: TerminalSession): TerminalSession => {
      const write = async (data: string) => void written.push([session.id, data]);
      const writeAutomatic = async (data: string) => {
        await write(data);
        return { kind: "allowed" } as const;
      };
      return { ...session, write, writeAutomatic };
    };
    backend.page = () => {
      const made = page();
      const start = made.client.open.bind(made.client);
      const attach = made.client.attach!.bind(made.client);
      made.client.open = async (...args) => noting(await start(...args));
      made.client.attach = async (...args) => {
        await answered;
        return noting(await attach(...args));
      };
      return made;
    };
    const app = await load(backend, store, true, { gateInput: () => ({ kind: "allowed" }) });
    app.commands.run("pane.splitRight");
    const [waiting, peer] = terminals(app);
    const host = document.body.appendChild(document.createElement("div"));
    peer!.attach(host);
    await vi.waitFor(() => expect(peer!.status.kind).toBe("running"));
    const both = paneIds(app.workspace.activeTab!.root);
    if (before) {
      app.terminalInput.broadcast.set(both);
      await vi.waitUntil(() => app.terminalInput.broadcast.targets(both[0]!).length === 1);
    }
    // A mouse report waits as well, and is for its own pane only.
    waiting!.terminal.input("\x1b[<35;1;1M", true);
    waiting!.terminal.input("x", true);
    if (!before) app.terminalInput.broadcast.set(both);
    answer?.();
    const own = () => written.filter(([id]) => id === held.view.id).map(([, data]) => data);
    await vi.waitFor(() => expect(own().join("")).toBe("\x1b[<35;1;1Mx"));
    await settle();
    await settle();
    const shared = () => written.filter(([id]) => id === peer!.sessionId);
    await vi.waitFor(() => expect(shared()).toEqual(before ? [[peer!.sessionId, "x"]] : []));
    host.remove();
  });

  it("says nothing of a closed tab whose session was over", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    backend.run({ outlives: true });
    await load(backend, store);
    await settle();
    backend.sessions.clear();
    backend.listError = new Error("busy");
    vi.spyOn(console, "warn").mockImplementation(() => {});
    let answer: (() => void) | undefined;
    const answered = new Promise<void>((resolve) => (answer = resolve));
    const over = new SessionCommandError({ code: "not_found", message: "no session" });
    const page = backend.page.bind(backend);
    const ends = vi.fn<() => Promise<void>>(async () => Promise.reject(over));
    backend.page = () => {
      const made = page();
      made.client.attach = async () => {
        await answered;
        throw over;
      };
      made.client.end = ends;
      return made;
    };
    const app = await load(backend, store);
    terminals(app)[0]!.dispose();
    answer?.();
    await vi.waitFor(() => expect(ends).toHaveBeenCalled());
    await settle();
    expect(app.hosts.getSnapshot().notice ?? "").not.toContain("may still run");
    expect(backend.started).toBe(1);
  });

  it("does not call an agent ended while nobody knows whether it runs", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const conversation = { id: "c1", cli: "codex", hostId: null } as const;
    const agent = backend.run({
      outlives: true,
      runsAgent: true,
      agent: {
        key: { hostId: null, runtimeId: "pty", instance: "i" },
        cli: "codex",
        project: null,
        conversation: "c1",
      },
    });
    await load(backend, store);
    await settle();
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const unavailable = new SessionCommandError({ code: "unavailable", message: "It may run." });
    backend.listError = unavailable;
    backend.attachError = unavailable;
    const app = await load(backend, store);
    const [pane] = terminals(app);
    await vi.waitFor(() => expect(pane!.status.kind).toBe("failed"));
    expect(pane!.mayStillRun).toBe(true);
    expect(pane!.keptSession).toBe(agent.view.id);
    expect(pane!.lostConversation).toBeUndefined();
    await settle();
    expect(JSON.stringify(store.saved)).toContain(agent.view.id);
    // It is known again, and gone: only now its conversation can go on.
    backend.attachError = undefined;
    backend.sessions.clear();
    pane!.retry();
    await vi.waitFor(() => expect(pane!.status.kind).toBe("exited"));
    expect(pane!.lostConversation).toEqual(conversation);
    expect(backend.started).toBe(1);
  });

  it("keeps the session of an agent with no conversation while nobody knows", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const agent = backend.run({
      outlives: true,
      runsAgent: true,
      agent: {
        key: { hostId: null, runtimeId: "pty", instance: "i" },
        cli: "codex",
        project: null,
        conversation: null,
      },
    });
    await load(backend, store);
    await settle();
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const unavailable = new SessionCommandError({ code: "unavailable", message: "It may run." });
    backend.listError = unavailable;
    backend.attachError = unavailable;
    const app = await load(backend, store);
    const [pane] = terminals(app);
    await vi.waitFor(() => expect(pane!.mayStillRun).toBe(true));
    await settle();
    expect(JSON.stringify(store.saved)).toContain(agent.view.id);
    backend.attachError = undefined;
    pane!.retry();
    await vi.waitFor(() => expect(pane!.status.kind).toBe("running"));
    expect(backend.started).toBe(1);
  });

  it("gives a session to one pane only, and a named workspace none", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    const kept = backend.run();
    const app = await load(backend, store);
    await settle();
    const [tab] = store.saved!.tabs;
    expect(tab!.tree).toMatchObject({ kind: "pane", session: kept.view.id });
    const saveNamed = vi.spyOn(store, "saveNamed");
    await app.savedWorkspaces.saveNamedWorkspace("Copy");
    expect(saveNamed).toHaveBeenCalledOnce();
    expect(JSON.stringify(saveNamed.mock.calls)).not.toContain(kept.view.id);
    // A store with the same session twice, as a hand-made copy would have.
    await store.save({ ...store.saved!, tabs: [tab!, { ...tab!, id: "again" }] });
    const next = await load(backend, store);
    expect(terminals(next).map((one) => one.keptSession)).toEqual([kept.view.id, undefined]);
    expect(kept.attaches).toBe(2);
  });

  it("says that a session is recorded still, also while the saved tabs are held", async () => {
    const backend = new Backend();
    const store = fakeWorkspace();
    await load(backend, store);
    await settle();
    backend.sessions.clear();
    // Not saved: the workspace kept before is held for Restore session.
    const recorded = backend.run();
    const recordings = fakeRecordings(() => false);
    const { id } = await recordings.start(
      recorded.view.id,
      { cols: 80, rows: 24 },
      "zsh",
      null,
      null,
    );
    store.relaunch();
    const app = await load(backend, store, false, { recordings });
    expect(app.start.getSnapshot().restore).toEqual({ kind: "held" });
    const [shown] = terminals(app);
    expect(shown!.keptSession).toBe(recorded.view.id);
    await vi.waitFor(() => expect(shown!.getRecording()?.id).toBe(id));
    // It can be stopped too while its holder does not answer.
    recorded.viewer!.onAway?.(true);
    await vi.waitFor(() => expect(shown!.status.kind).toBe("away"));
    app.workspace.activateTab(app.workspace.getSnapshot().tabs[0]!.id);
    await app.terminalTools.toggleRecording();
    expect(shown!.getRecording()).toBeUndefined();
  });
});
