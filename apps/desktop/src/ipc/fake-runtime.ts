// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// An in-memory tmux for the e2e build and the unit tests. It keeps the rules
// of the backend the view depends on: an attach checks the runtime instance,
// the session id and the witness before it opens anything; a key is held by
// one client at a time; a session whose windows hold one pane attaches in
// control mode and any other uses tmux's own client; a window that is shown
// again draws what it showed before; and every command is recorded, so a test
// can assert that nothing but an explicit create ever creates.

import type { MigrationNoticeClient } from "./migration-notice.ts";
import { FAKE_SESSIONS } from "./fake-inventory.ts";
import {
  type GridSize,
  type RuntimeClient,
  SessionCommandError,
  type SessionEvents,
  type SessionSpec,
  type TabWindowView,
  type TerminalSession,
  type TopologyView,
} from "./sessions.ts";
import type { CommandError } from "./bindings.ts";

export interface FakeWindow {
  index: number;
  name: string;
  panes: number;
}

export interface FakeSession {
  id: string;
  name: string;
  witness: number;
  windows: FakeWindow[];
}

interface HostState {
  instance: string;
  running: boolean;
  nextId: number;
  clock: number;
  sessions: FakeSession[];
  /** What each window drew, by session id and window index. */
  transcripts: Map<string, string>;
  /** The session each creation token made. */
  tokens: Map<string, string>;
}

interface Client {
  host: string;
  session: string;
  topology: ((event: TopologyView) => void) | undefined;
  /** Panes shown now. */
  shown: Set<number>;
  /** Attaches of a pane another session still shows, waiting for it to go. */
  waiting: Map<number, Set<() => void>>;
  alive: boolean;
}

declare global {
  /** Controls of the fake tmux for tests: set up by this module in the e2e build. */
  var tauminusFakeRuntime: typeof fakeRuntimeControls | undefined;
}

const hosts = new Map<string, HostState>();
/** Keys with a live client: `host key`. */
const held = new Map<string, () => void>();
/** The backend's grace with no pane shown while windows remain. */
const UNSEEN_GRACE_MS = 10_000;
/** How long the backend waits for the session showing a pane to close. */
const PANE_RELEASE_WAIT_MS = 5_000;
/** The round trip between a detach and tmux's `%exit` that ends the client. */
const EXIT_DELAY_MS = 15;
const graceTimers = new Set<ReturnType<typeof setTimeout>>();
/** What ends each live pane of a host when its link is lost, by host. */
const losers = new Map<string, Set<() => void>>();

function onLoss(hostId: string, lose: () => void): () => void {
  let set = losers.get(hostId);
  if (!set) {
    set = new Set();
    losers.set(hostId, set);
  }
  set.add(lose);
  return () => set.delete(lose);
}
const controls = new Map<number, Client>();
let nextControl = 1;
/** One entry per command the app sent, in order: `attach $0`, `create work`, and so on. */
const log: string[] = [];
let checkFailure: string | null = null;
/** The next create makes its session, and its reply is lost. */
let loseCreateReply = false;
/** The next detach request is sent, and its end never arrives. */
let loseDetach = false;
/** The next create's first pane fails to attach, after its reply came. */
let failFirstPaneAttach = false;

function fail(code: CommandError["code"], message: string): SessionCommandError {
  return new SessionCommandError({ code, message });
}

function seeded(): FakeSession[] {
  return FAKE_SESSIONS.map((s) => ({
    id: s.id,
    name: s.name,
    witness: s.witness ?? 0,
    windows: s.windows.map((w) => ({ index: w.index, name: w.name, panes: w.panes })),
  }));
}

function host(id: string): HostState {
  let state = hosts.get(id);
  if (!state) {
    state = {
      instance: "tmux:4242:1700000000",
      running: true,
      nextId: 10,
      clock: 1_700_000_200,
      sessions: seeded(),
      transcripts: new Map(),
      tokens: new Map(),
    };
    hosts.set(id, state);
  }
  return state;
}

const keyOf = (hostId: string, instance: string, id: string) =>
  `${hostId}\u0000${instance}\u0000${id}`;

function windowViews(session: FakeSession): TabWindowView[] {
  return session.windows.map((w) => ({ window: w.index, pane: w.index + 1, name: w.name }));
}

/** What tests may change in, or read from, the fake tmux. */
export const fakeRuntimeControls = {
  /** Every command sent, in order. */
  commands: () => [...log],
  reset() {
    hosts.clear();
    held.clear();
    for (const timer of graceTimers) clearTimeout(timer);
    graceTimers.clear();
    losers.clear();
    controls.clear();
    log.length = 0;
    checkFailure = null;
    loseCreateReply = false;
    loseDetach = false;
    failFirstPaneAttach = false;
    nextControl = 1;
  },
  /** The server restarts: another instance, no sessions, ids from `$0` again. */
  restart(hostId: string) {
    const state = host(hostId);
    const pid = Number(state.instance.split(":")[1]) + 1;
    state.instance = `tmux:${pid}:${1_700_000_000 + pid}`;
    state.sessions = [];
    state.nextId = 0;
    state.running = true;
  },
  /** Every host's server restarts. */
  restartAll() {
    for (const id of hosts.keys()) fakeRuntimeControls.restart(id);
  },
  /** A session ends on the host. */
  end(hostId: string, id: string) {
    const state = host(hostId);
    state.sessions = state.sessions.filter((s) => s.id !== id);
    if (state.sessions.length === 0) state.running = false;
  },
  /** Another session takes the id of the one that was there. */
  replace(hostId: string, id: string, name: string, windows: FakeWindow[]) {
    const state = host(hostId);
    state.clock += 1;
    state.sessions = [
      ...state.sessions.filter((s) => s.id !== id),
      { id, name, witness: state.clock, windows },
    ];
  },
  /** A session of the test's own on the host. */
  add(hostId: string, session: FakeSession) {
    const state = host(hostId);
    state.sessions = [...state.sessions.filter((s) => s.id !== session.id), session];
    state.running = true;
  },
  /**
   * The SSH link of a host drops: every client of it ends as the backend
   * ends them, with the link lost. The sessions stay on the host.
   */
  loseLink(hostId: string) {
    const lose = [...(losers.get(hostId) ?? [])];
    losers.delete(hostId);
    for (const end of lose) end();
  },
  /** A window of a control's session is renamed on the host. */
  remoteRename(control: number, window: number, name: string) {
    const client = controls.get(control);
    if (!client?.alive) return;
    const shown = host(client.host)
      .sessions.find((s) => s.id === client.session)
      ?.windows.find((w) => w.index === window);
    if (shown) shown.name = name;
    client.topology?.({ kind: "renamed", window, name });
  },
  /** A window of a control's session is closed on the host. */
  remoteClose(control: number, window: number) {
    const client = controls.get(control);
    if (!client?.alive) return;
    const session = host(client.host).sessions.find((s) => s.id === client.session);
    if (session) session.windows = session.windows.filter((w) => w.index !== window);
    client.topology?.({ kind: "closed", window });
  },
  /** The next create makes its session on the host, and its reply never arrives. */
  loseNextCreateReply() {
    loseCreateReply = true;
  },
  /** The next Detach is sent, then the link drops: its end never arrives. */
  loseNextDetach() {
    loseDetach = true;
  },
  /** The link drops after the next create answered, before its first pane attaches. */
  failNextFirstPaneAttach() {
    failFirstPaneAttach = true;
  },
  /** The next check cannot run: it fails with `message`, once. */
  failNextCheck(message: string | null) {
    checkFailure = message;
  },
  instance: (hostId: string) => host(hostId).instance,
  sessions: (hostId: string) => host(hostId).sessions.map((s) => Object.assign({}, s)),
  /** The fake client of a control, to end the session from the host's side. */
  hostEnds(control: number) {
    const client = controls.get(control);
    client?.topology?.({ kind: "ended", reason: null, lost: false });
  },
};

if (import.meta.env.MODE === "e2e") globalThis.tauminusFakeRuntime = fakeRuntimeControls;

function release(client: Client, key: string) {
  client.alive = false;
  held.delete(key);
}

/**
 * The client's end reaches the view after a round trip, as tmux's `%exit`
 * does: its key is free at once, and the end is announced later.
 */
function announceEnd(client: Client, event: TopologyView) {
  setTimeout(() => client.topology?.(event), EXIT_DELAY_MS);
}

/**
 * As the backend's attach of a pane: a pane another session still shows
 * is waited for until that session closes, then refused.
 */
async function paneFree(client: Client, window: number): Promise<void> {
  if (!client.shown.has(window)) return;
  await new Promise<void>((resolve, reject) => {
    const waiters = client.waiting.get(window) ?? new Set();
    client.waiting.set(window, waiters);
    const free = () => {
      clearTimeout(timer);
      resolve();
    };
    const timer = setTimeout(() => {
      waiters.delete(free);
      reject(fail("not_found", "no such tmux pane"));
    }, PANE_RELEASE_WAIT_MS);
    waiters.add(free);
  });
}

/** A shell the fake draws a window in, by the fake shell factory of `fake.ts`. */
export type NewShell = (banner: string, record: (text: string) => void) => TerminalSession;

async function showWindow(
  hostId: string,
  clientId: number,
  window: number,
  newShell: NewShell,
  events: SessionEvents,
): Promise<TerminalSession> {
  const client = controls.get(clientId);
  if (!client || !client.alive) throw fail("not_found", "the tmux session ended");
  await paneFree(client, window);
  if (!client.alive) throw fail("not_found", "the tmux session ended");
  const state = host(hostId);
  const session = state.sessions.find((s) => s.id === client.session);
  const shown = session?.windows.find((w) => w.index === window);
  if (!session || !shown) throw fail("not_found", "no such tmux pane");
  log.push(`pane ${clientId} ${window}`);
  const slot = `${session.id}\u0000${window}`;
  const before = state.transcripts.get(slot);
  const banner =
    before === undefined ? `window ${window}: ${shown.name}\r\n` : before.replace(/\$ $/, "");
  // The shell prints the banner, and that print is recorded: what it shows
  // again is what it showed, once.
  let text = "";
  client.shown.add(window);
  const inner = newShell(banner, (printed) => {
    text += printed;
    state.transcripts.set(slot, text);
  });
  let hidden = false;
  const hide = () => {
    if (hidden) return;
    hidden = true;
    client.shown.delete(window);
    for (const free of client.waiting.get(window) ?? []) free();
    client.waiting.delete(window);
    // As the backend does: with no pane shown the client stays while windows
    // remain, for a tab that shows another, and detaches when none is left.
    if (client.alive && client.shown.size === 0 && session.windows.length === 0) {
      log.push(`detach ${clientId} (no pane shown)`);
      release(client, keyOf(hostId, state.instance, session.id));
    } else if (client.alive && client.shown.size === 0) {
      // Windows remain: the backend waits its grace for a replacement, and
      // detaches the client if nothing is shown by then.
      const timer = setTimeout(() => {
        graceTimers.delete(timer);
        if (!client.alive || client.shown.size > 0) return;
        log.push(`detach ${clientId} (grace)`);
        release(client, keyOf(hostId, state.instance, session.id));
        announceEnd(client, { kind: "ended", reason: "detached", lost: false });
      }, UNSEEN_GRACE_MS);
      graceTimers.add(timer);
    }
  };
  const close = inner.close.bind(inner);
  inner.close = async () => {
    hide();
    await close();
  };
  const forget = onLoss(hostId, () => {
    hidden = true;
    client.shown.delete(window);
    for (const free of client.waiting.get(window) ?? []) free();
    client.waiting.delete(window);
    if (client.alive) {
      release(client, keyOf(hostId, state.instance, session.id));
      client.topology?.({ kind: "ended", reason: null, lost: true });
    }
    events.onExit(null, true);
  });
  const closing = inner.close.bind(inner);
  inner.close = async () => {
    forget();
    await closing();
  };
  return inner;
}

export const fakeRuntime = {
  async open(
    spec: Extract<SessionSpec, { kind: "runtime" | "runtime-new" }>,
    size: GridSize,
    events: SessionEvents,
    newShell: NewShell,
  ): Promise<TerminalSession> {
    void size;
    const state = host(spec.hostId);
    if (spec.kind === "runtime" && spec.control !== undefined && spec.window !== undefined) {
      return await showWindow(spec.hostId, spec.control, spec.window, newShell, events);
    }
    // The backend answers after a round trip.
    await new Promise((resolve) => setTimeout(resolve, 5));
    let session: FakeSession;
    let instance = state.instance;
    if (spec.kind === "runtime-new") {
      // Before a create, the host is asked whether an earlier try with this
      // token made the session. A check that cannot run makes nothing.
      if (checkFailure !== null) {
        const message = checkFailure;
        checkFailure = null;
        throw fail("check_failed", message);
      }
      const madeBefore = spec.token === undefined ? undefined : state.tokens.get(spec.token);
      const existing =
        madeBefore === undefined ? undefined : state.sessions.find((s) => s.id === madeBefore);
      if (existing) {
        log.push(`find ${spec.token}`);
        session = existing;
        instance = state.instance;
      } else {
        log.push(`create ${spec.name ?? "(unnamed)"}`);
        if (!state.running) {
          state.running = true;
          state.instance = fakeRuntimeControls.instance(spec.hostId);
        }
        state.clock += 1;
        const name = spec.name ?? `tauminus-${state.nextId}`;
        if (state.sessions.some((s) => s.name === name)) {
          throw fail("already_exists", `a tmux session named ${name} exists`);
        }
        session = {
          id: `$${state.nextId}`,
          name,
          witness: state.clock,
          windows: [{ index: 0, name: "shell", panes: 1 }],
        };
        state.nextId += 1;
        state.sessions.push(session);
        instance = state.instance;
        if (spec.token !== undefined) state.tokens.set(spec.token, session.id);
        if (loseCreateReply) {
          loseCreateReply = false;
          throw fail("check_failed", "The host did not answer.");
        }
      }
    } else {
      log.push(`attach ${spec.key.runtimeId}`);
      if (checkFailure !== null) {
        const message = checkFailure;
        checkFailure = null;
        throw fail("check_failed", message);
      }
      if (!state.running) {
        throw fail(
          "session_gone",
          "tmux is not running on this host. The session no longer exists.",
        );
      }
      if (spec.key.instance !== state.instance) {
        throw fail(
          "session_changed",
          "The tmux server on this host restarted, or another session now has this id. This session is gone.",
        );
      }
      const found = state.sessions.find((s) => s.id === spec.key.runtimeId);
      if (!found) throw fail("session_gone", "Session ended on host.");
      if (found.witness !== spec.witness) {
        throw fail(
          "session_changed",
          "The tmux server on this host restarted, or another session now has this id. This session is gone.",
        );
      }
      session = found;
    }
    const key = keyOf(spec.hostId, instance, session.id);
    if (held.has(key)) throw fail("already_exists", "this session is already open");
    const info = {
      key: { instance, runtimeId: session.id },
      witness: session.witness,
    };
    if (spec.kind === "runtime-new") {
      // The reply is here: the pane keeps the key before anything attaches.
      events.runtime?.created({ key: info.key, witness: info.witness });
      if (failFirstPaneAttach) {
        failFirstPaneAttach = false;
        throw fail("connect_failed", "The link dropped before the window attached.");
      }
    }
    const split = session.windows.some((w) => w.panes > 1);
    if (split) {
      // tmux's own client draws its layout in one terminal.
      const shell = newShell(
        `[${session.name}] ${session.windows.map((w) => `${w.index}:${w.name}`).join(" ")}\r\n`,
        () => {},
      );
      let live = true;
      const end = () => {
        live = false;
        held.delete(key);
      };
      held.set(key, end);
      const forget = onLoss(spec.hostId, () => {
        if (live) end();
        events.onExit(null, true);
      });
      const close = shell.close.bind(shell);
      shell.close = async () => {
        forget();
        if (live) end();
        await close();
      };
      events.runtime?.attached({ path: "pty", ...info });
      return shell;
    }
    const control = nextControl;
    nextControl += 1;
    const client: Client = {
      host: spec.hostId,
      session: session.id,
      topology: events.runtime ? (event) => events.runtime?.topology(event) : undefined,
      shown: new Set(),
      waiting: new Map(),
      alive: true,
    };
    controls.set(control, client);
    held.set(key, () => release(client, key));
    const windows = windowViews(session);
    const [first] = session.windows;
    if (!first) throw fail("not_found", "the tmux session has no window");
    const shell = await showWindow(spec.hostId, control, first.index, newShell, events);
    events.runtime?.attached({
      path: "control",
      ...info,
      control,
      windows,
    });
    return shell;
  },
};

export const fakeRuntimeClient: RuntimeClient = {
  async newWindow(control) {
    const client = controls.get(control);
    if (!client?.alive) throw fail("not_found", "the tmux session ended");
    log.push(`newWindow ${control}`);
    const state = host(client.host);
    const session = state.sessions.find((s) => s.id === client.session);
    if (!session) return;
    const index = Math.max(-1, ...session.windows.map((w) => w.index)) + 1;
    session.windows.push({ index, name: "new", panes: 1 });
    client.topology?.({ kind: "window", window: index, pane: index + 1, name: "new" });
  },
  async detach(control) {
    const client = controls.get(control);
    log.push(`detach ${control}`);
    if (loseDetach) {
      loseDetach = false;
      return;
    }
    if (!client?.alive) throw fail("not_found", "the tmux session ended");
    const state = host(client.host);
    // The key is free at once, as the backend marks the client closing; its
    // end comes with tmux's `%exit`, a round trip later.
    release(client, keyOf(client.host, state.instance, client.session));
    announceEnd(client, { kind: "ended", reason: "detached", lost: false });
  },
};

/** The migration notice a test sets: shown once, then dismissed. */
let notice: string | null = null;
export const fakeMigrationNoticeControls = {
  set(text: string | null) {
    notice = text;
    fakeMigrationNoticeControls.calls.length = 0;
  },
  calls: [] as string[],
};

export const fakeMigrationNotice: MigrationNoticeClient = {
  async get() {
    fakeMigrationNoticeControls.calls.push("get");
    return notice;
  },
  async dismiss() {
    fakeMigrationNoticeControls.calls.push("dismiss");
    notice = null;
  },
};
