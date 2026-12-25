// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useLayoutEffect, useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import "@/app/styles.css";
import {
  type GridSize,
  type SessionClient,
  SessionCommandError,
  type SessionEvents,
  type SessionSpec,
  type TerminalSession,
} from "@/ipc/index.ts";
import type { HostLinkClient, LinkView } from "@/ipc/host-links.ts";
import type { AttachedState, ScreenAbove, ShellMarkView, ShellStateView } from "@/ipc/sessions.ts";

import { isLive } from "../workspace/close-tab.ts";
import { type AutomaticAdmission, AutomaticInput } from "./auto-input.ts";
import { DEFAULT_TERMINAL_CONFIG, fixedFeed } from "./config.ts";
import { TerminalController } from "./controller.ts";
import type { RecordedCommand } from "./recorder.ts";
import { TerminalView } from "./TerminalView.tsx";

const ID = "0123456789abcdef0123456789abcdef";
const SIZE: GridSize = { cols: 60, rows: 12 };
const encoder = new TextEncoder();
const gone = () => new SessionCommandError({ code: "not_found", message: "no such session" });

const unlisted = () =>
  new SessionCommandError({ code: "unavailable", message: "It may still run." });

const controllers: TerminalController[] = [];
afterEach(() => {
  for (const controller of controllers.splice(0)) controller.dispose();
});

/** A backend with one session that runs already, or that it does not know. */
class LiveSession implements SessionClient {
  readonly opened: SessionSpec[] = [];
  readonly attached: string[] = [];
  readonly ended: string[] = [];
  /** What `attach` fails with, taken one a call. */
  failures: unknown[] = [];
  events!: SessionEvents;
  /** Offset of the next byte the session prints. */
  at = 0;
  readonly session = {
    id: ID,
    write: vi.fn<TerminalSession["write"]>(async () => {}),
    writeBytes: vi.fn<TerminalSession["writeBytes"]>(async () => {}),
    resize: vi.fn<TerminalSession["resize"]>(async () => {}),
    acknowledge: vi.fn<TerminalSession["acknowledge"]>(async () => {}),
    close: vi.fn<TerminalSession["close"]>(async () => {}),
  } satisfies TerminalSession;
  extra: Partial<TerminalSession> = {};
  begin: (events: SessionEvents) => void;

  constructor(contents: string, shell: Partial<ShellStateView> = {}, at = 1000) {
    this.at = at;
    this.begin = (events) => {
      const state: AttachedState = {
        size: SIZE,
        at,
        shell: {
          title: null,
          folder: null,
          program: null,
          firstFolder: null,
          prompted: false,
          numbered: 0,
          marks: [],
          ...shell,
        },
        inputEpoch: 3,
      };
      events.onGrid?.(SIZE);
      events.onAttached?.(state);
      events.onScreenSnapshot?.(SIZE, contents, [], at);
    };
  }

  async open(spec: SessionSpec, _size: GridSize, events: SessionEvents): Promise<TerminalSession> {
    this.opened.push(spec);
    this.events = events;
    return { ...this.session, id: "f".repeat(32) };
  }

  async attach(id: string, events: SessionEvents): Promise<TerminalSession> {
    this.attached.push(id);
    const failure = this.failures.shift();
    if (failure) throw failure;
    this.events = events;
    this.begin(events);
    return { ...this.session, ...this.extra };
  }

  async end(id: string): Promise<void> {
    this.ended.push(id);
  }

  /** The scrollback comes, with the screen once more. */
  scrollback(older: string): void {
    const shell = {
      title: null,
      folder: null,
      program: null,
      firstFolder: null,
      prompted: false,
      numbered: 0,
      marks: [],
    };
    const rows = `\u0018\u001bc${older}\r\n${"\n".repeat(SIZE.rows - 1)}\u001b[H`;
    this.events.onScreenSnapshot?.(SIZE, "$ ", [], this.at, { rows, fresh: true, shell });
  }

  /** The program prints `text` now. */
  print(text: string): void {
    const data = encoder.encode(text);
    this.events.onOutput(data, undefined, this.at);
    this.at += data.byteLength;
  }
}

type Options = NonNullable<ConstructorParameters<typeof TerminalController>[1]>;

function adopt(sessions: LiveSession, options: Options = {}): TerminalController {
  const controller = new TerminalController(sessions, { adopt: ID, ...options });
  controllers.push(controller);
  controller.adopt();
  return controller;
}

function written(sessions: LiveSession): string {
  return sessions.session.write.mock.calls.map(([data]) => data).join("");
}

async function painted(controller: TerminalController): Promise<void> {
  await vi.waitFor(() => {
    expect(controller.status.kind).not.toBe("starting");
    expect(controller.inputLocked).toBe(false);
  });
}

async function print(controller: TerminalController, sessions: LiveSession, text: string) {
  sessions.print(text);
  await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
}

function screen(controller: TerminalController): string[] {
  const { active } = controller.terminal.buffer;
  const lines: string[] = [];
  for (let y = 0; y < active.length; y += 1)
    lines.push(active.getLine(y)?.translateToString(true) ?? "");
  while (lines.at(-1) === "") lines.pop();
  return lines;
}

const mark = (
  data: string,
  at: [number, number] | null,
  ageMs = 0,
  folder: string | null = null,
): ShellMarkView => ({ data, at, ageMs, folder });

const read = (controller: TerminalController) => ({
  // Every reading of the marks counts its blocks on.
  target: { ...controller.copyTarget, id: undefined },
  folder: controller.folder,
  jump: controller.canJump,
});

/** `$ make` ran for two seconds and failed; `$ gi` is being typed. */
const SHELL_SCREEN = "$ make\r\nno rule\r\n$ gi";
const SHELL: Partial<ShellStateView> = {
  title: "~/work",
  program: "ShellIntegrationVersion=14;shell=zsh",
  firstFolder: "file://mac.local/work",
  prompted: true,
  numbered: 7,
  marks: [
    mark("A", [0, 0], 9000, "file://mac.local/work"),
    mark("B", [0, 2], 9000),
    mark("C", [1, 0], 5000),
    mark("D;2", [2, 0], 3000),
    mark("A", [2, 0], 3000, "file://mac.local/work/sub"),
    mark("B", [2, 2], 3000),
  ],
};

/** The scrollback that follows the screen, with where the marks are then. */
const scrollback = (shell: Partial<ShellStateView> = SHELL, rows = "older\r\n"): ScreenAbove => ({
  rows: `\x18\x1bc${rows}${"\n".repeat(SIZE.rows - 1)}\x1b[H`,
  fresh: true,
  shell: {
    title: null,
    folder: null,
    program: null,
    firstFolder: null,
    prompted: false,
    numbered: 0,
    marks: [],
    ...shell,
  },
});

describe("a terminal that shows a session already running", () => {
  it("shows its screen, title, folder and commands before any view is there", async () => {
    const sessions = new LiveSession(SHELL_SCREEN, SHELL);
    const controller = adopt(sessions);
    await painted(controller);
    expect(controller.status.kind).toBe("running");
    expect(sessions.opened).toEqual([]);
    expect(controller.sessionId).toBe(ID);
    expect(controller.keptSession).toBe(ID);
    expect(screen(controller)).toEqual(["$ make", "no rule", "$ gi"]);
    expect(controller.title).toBe("~/work");
    expect(controller.folder).toBe("/work/sub");
    expect(controller.trustedFolder).toBe("/work/sub");
    expect(controller.canJump).toBe(true);
    expect(controller.copyTarget).toMatchObject({ exit: 2, place: "/work", time: "2.0s" });
    expect(controller.inputEpoch).toBeGreaterThanOrEqual(3);
    // Its size is the session's until a view measures its own.
    expect(sessions.session.resize).not.toHaveBeenCalled();
  });

  it("keeps the shell's marks when its scrollback comes after its screen", async () => {
    const above = scrollback();
    const first = adopt(new LiveSession(SHELL_SCREEN, SHELL));
    await painted(first);
    const recorded: RecordedCommand[] = [];
    const sessions = new LiveSession(SHELL_SCREEN, SHELL);
    const controller = adopt(sessions, {
      beginRecord: () => (entry) => {
        recorded.push(entry);
      },
    });
    await painted(controller);
    sessions.events.onScreenSnapshot?.(SIZE, SHELL_SCREEN, [], sessions.at, above);
    await vi.waitFor(() => expect(screen(controller)[0]).toBe("older"));
    expect(screen(controller).slice(1)).toEqual(screen(first));
    expect(read(controller)).toEqual(read(first));
    // And numbers the next command as the backend does.
    await print(controller, sessions, "t status");
    controller.type("\r");
    await vi.waitFor(() => expect(sessions.session.write).toHaveBeenCalled());
    await print(
      controller,
      sessions,
      "\r\n\x1b]133;C\x07clean\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07",
    );
    await vi.waitFor(() => expect(recorded).toHaveLength(1));
    expect(recorded[0]).toMatchObject({ command: "git status", mark: { ordinal: 9, exit: 0 } });
  });

  it("reads the marks that came between its screen and its scrollback", async () => {
    const recorded: RecordedCommand[] = [];
    const sessions = new LiveSession("$ make\r\nworking\r\n", {
      numbered: 7,
      marks: [mark("A", [0, 0]), mark("B", [0, 2]), mark("C", [1, 0])],
    });
    const controller = adopt(sessions, {
      beginRecord: () => (entry) => {
        recorded.push(entry);
      },
    });
    await painted(controller);
    await print(controller, sessions, "\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
    const before = read(controller);
    const above = scrollback({
      numbered: 7,
      marks: [
        mark("A", [0, 0]),
        mark("B", [0, 2]),
        mark("C", [1, 0]),
        mark("D;0", [2, 0]),
        mark("A", [2, 0]),
        mark("B", [2, 2]),
      ],
    });
    sessions.events.onScreenSnapshot?.(SIZE, "$ make\r\nworking\r\n$ ", [], sessions.at, above);
    await vi.waitFor(() => expect(screen(controller)[0]).toBe("older"));
    expect(read(controller)).toMatchObject({
      target: { exit: before.target.exit },
      jump: before.jump,
    });
    await print(controller, sessions, "date");
    controller.type("\r");
    await vi.waitFor(() => expect(sessions.session.write).toHaveBeenCalled());
    await print(
      controller,
      sessions,
      "\r\n\x1b]133;C\x07today\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07",
    );
    await vi.waitFor(() => expect(recorded).toHaveLength(1));
    expect(recorded[0]).toMatchObject({ command: "date", mark: { ordinal: 9, exit: 0 } });
  });

  it("loses no key typed before and while its scrollback comes", async () => {
    const sessions = new LiveSession("$ ");
    const config = fixedFeed({ ...DEFAULT_TERMINAL_CONFIG, paste: "always" });
    const controller = adopt(sessions, { config });
    await painted(controller);
    const gate = new EventTarget();
    sessions.session.write.mockImplementationOnce(
      () =>
        new Promise<void>((resolve) => {
          gate.addEventListener("open", () => resolve());
        }),
    );
    const keys = (text: string) => {
      for (const key of text) controller.terminal.input(key, true);
    };
    keys("make");
    const rows = "an ordinary line of a build log, not very long\r\n".repeat(20_000);
    // Cursor keys and a paste mean what the program asked for, not what the
    // terminal is set to while it is painted.
    const contents = "\x1b[?1h\x1b[?2004h$ ";
    sessions.events.onScreenSnapshot?.(SIZE, contents, [], sessions.at, scrollback({}, rows));
    keys(" all");
    expect(controller.inputLocked).toBe(false);
    expect(controller.getScreenGap()).toBe(false);
    // Now it is being written, and its modes come last.
    await new Promise((resolve) => {
      setTimeout(resolve, 0);
    });
    expect(controller.terminal.modes.applicationCursorKeysMode).toBe(false);
    keys("!");
    controller.terminal.input("\x1b[A", true);
    controller.terminal.input("one\rtwo", true);
    expect(written(sessions)).toBe("m");
    gate.dispatchEvent(new Event("open"));
    await vi.waitFor(() =>
      expect(written(sessions)).toBe("make all!\x1bOA\x1b[200~one\rtwo\x1b[201~"),
    );
  });

  it("keeps what comes from elsewhere behind the keys typed before it", async () => {
    const sessions = new LiveSession("$ ");
    const config = fixedFeed({ ...DEFAULT_TERMINAL_CONFIG, paste: "always" });
    const controller = adopt(sessions, { config });
    await painted(controller);
    const above = scrollback();
    sessions.events.onScreenSnapshot?.(SIZE, "\x1b[?2004h$ ", [], sessions.at, above);
    controller.terminal.input("a", true);
    controller.typeShared("b");
    controller.type("c");
    const finish = vi.fn<(sent: boolean) => void>();
    const write = vi.fn<AutomaticAdmission["write"]>(async (session, data) => {
      await session.write(data);
      return true;
    });
    controller.withAutomaticInput({ finish, write }, () => controller.type("d"));
    controller.typeShared("\x1b[200~e\rf\x1b[201~");
    controller.terminal.input("g", true);
    expect(written(sessions)).toBe("");
    expect(finish).not.toHaveBeenCalled();
    await vi.waitFor(() => expect(written(sessions)).toBe("abcd\x1b[200~e\rf\x1b[201~g"));
    expect(finish.mock.calls).toEqual([[true]]);
  });

  it("does not run a paste that starts with an escape while its scrollback comes", async () => {
    const sessions = new LiveSession("$ ");
    const config = fixedFeed({ ...DEFAULT_TERMINAL_CONFIG, paste: "always" });
    const controller = adopt(sessions, { config });
    await painted(controller);
    const above = scrollback();
    sessions.events.onScreenSnapshot?.(SIZE, "\x1b[?2004h$ ", [], sessions.at, above);
    controller.terminal.input("\x1b[31m one\rtwo\r", true);
    controller.terminal.input("\x1b\r", true);
    await vi.waitFor(() =>
      expect(written(sessions)).toBe("\x1b[200~[31m one\rtwo\r\x1b[201~\x1b\r"),
    );
  });

  it("drops what waits when more output came than it can keep", async () => {
    const sessions = new LiveSession("$ ");
    const recoverScreen = vi.fn<() => Promise<void>>(async () => {});
    sessions.extra = { recoverScreen };
    const controller = adopt(sessions);
    await painted(controller);
    sessions.events.onScreenSnapshot?.(SIZE, "$ ", [], sessions.at, scrollback());
    controller.terminal.input("x", true);
    const finish = vi.fn<(sent: boolean) => void>();
    controller.withAutomaticInput({ finish, write: async () => true }, () => controller.type("y"));
    for (let n = 0; n < 9; n += 1) sessions.print("z".repeat(64 * 1024));
    expect(controller.inputLocked).toBe(true);
    expect(finish.mock.calls).toEqual([[false]]);
    expect(recoverScreen).toHaveBeenCalled();
    sessions.events.onScreenSnapshot?.(SIZE, "password: ", [], sessions.at);
    await painted(controller);
    controller.terminal.input("w", true);
    await vi.waitFor(() => expect(written(sessions)).toBe("w"));
  });

  it("sends Ctrl+C at once while its scrollback comes", async () => {
    const sessions = new LiveSession("$ ");
    const controller = adopt(sessions);
    await painted(controller);
    sessions.events.onScreenSnapshot?.(SIZE, "$ ", [], sessions.at, scrollback());
    controller.terminal.input("x", true);
    controller.terminal.input("\x03", true);
    await vi.waitFor(() => expect(written(sessions)).toBe("\x03"));
    await vi.waitFor(() => expect(screen(controller)[0]).toBe("older"));
    expect(written(sessions)).toBe("\x03");
  });

  it("drops what was typed when output was lost while its scrollback came", async () => {
    const sessions = new LiveSession("$ ");
    const controller = adopt(sessions);
    await painted(controller);
    sessions.events.onScreenSnapshot?.(SIZE, "$ ", [], sessions.at, scrollback());
    controller.terminal.input("x", true);
    sessions.events.onScreenGap?.();
    expect(controller.inputLocked).toBe(true);
    sessions.events.onScreenSnapshot?.(SIZE, "password: ", [], sessions.at);
    await painted(controller);
    controller.terminal.input("y", true);
    await vi.waitFor(() => expect(written(sessions)).toBe("y"));
    expect(screen(controller).at(-1)).toBe("password: ");
  });

  it("goes on with live output from the checkpoint, acknowledging only that", async () => {
    const sessions = new LiveSession("one\r\n", {}, 5_000_000_000);
    // Behind the checkpoint in the same task: it is not painted yet.
    const begin = sessions.begin;
    sessions.begin = (events) => {
      begin(events);
      sessions.print("two\r\n");
    };
    const controller = adopt(sessions);
    await painted(controller);
    await print(controller, sessions, "three");
    expect(screen(controller)).toEqual(["one", "two", "three"]);
    expect(controller.outputSeen).toBe(5_000_000_010);
    const flood = "x".repeat(200_000);
    await print(controller, sessions, flood);
    await vi.waitFor(() => {
      const acked = sessions.session.acknowledge.mock.calls.reduce((sum, [n]) => sum + n, 0);
      expect(acked).toBeGreaterThan(0);
      expect(acked).toBeLessThanOrEqual(flood.length + 10);
    });
  });

  it("numbers and records the next command as the backend does", async () => {
    const recorded: RecordedCommand[] = [];
    const sessions = new LiveSession(SHELL_SCREEN, SHELL);
    const controller = adopt(sessions, {
      beginRecord: () => (entry) => {
        recorded.push(entry);
      },
    });
    await painted(controller);
    expect(recorded).toEqual([]);
    await print(controller, sessions, "t status");
    controller.type("\r");
    await vi.waitFor(() => expect(sessions.session.write).toHaveBeenCalled());
    await print(
      controller,
      sessions,
      "\r\n\x1b]133;C\x07clean\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07",
    );
    await vi.waitFor(() => expect(recorded).toHaveLength(1));
    // Seven before the checkpoint's marks, and `make` in them.
    expect(recorded[0]).toMatchObject({
      command: "git status",
      output: "clean",
      exit: 0,
      mark: { ordinal: 9, exit: 0 },
    });
  });

  it("places the shell's marks once a full-screen program leaves", async () => {
    const sessions = new LiveSession("$ make\r\nno rule\r\n$ vim\r\n\x1b[?1049h\x1b[HFILE", {
      ...SHELL,
      marks: [...SHELL.marks!, mark("C", [3, 0], 1000)],
    });
    const controller = adopt(sessions);
    await painted(controller);
    expect(controller.terminal.buffer.active.type).toBe("alternate");
    await print(controller, sessions, "\x1b[?1049l\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07");
    expect(controller.copyTarget).toMatchObject({ exit: 0 });
    expect(controller.jumpToCommand(-1)).toBe(true);
    expect(screen(controller)).toEqual(["$ make", "no rule", "$ vim", "$ "]);
  });

  it("keeps the commands of a checkpoint in place when the pane narrows", async () => {
    const long = "y".repeat(50);
    const sessions = new LiveSession(`$ echo ${long}\r\n${long}\r\n$ `, {
      ...SHELL,
      marks: [
        mark("A", [0, 0]),
        mark("B", [0, 2]),
        mark("C", [1, 0]),
        mark("D;0", [2, 0]),
        mark("A", [2, 0]),
        mark("B", [2, 2]),
      ],
    });
    const controller = adopt(sessions);
    await painted(controller);
    const block = controller.copyTarget!;
    expect(controller.copyTarget).toMatchObject({ firstRow: 0, rows: 2 });
    controller.terminal.resize(30, 12);
    // Two rows of the command and two of its output.
    await vi.waitFor(() => expect(controller.copyTarget).toMatchObject({ firstRow: 0, rows: 4 }));
    expect(controller.copyTarget!.id).toBe(block.id);
  });

  it("answers queries in live output only", async () => {
    // A checkpoint never has these; an answer would be typed into the program.
    const sessions = new LiveSession("\x1b[6n\x1b[c\x1b]11;?\x07$ ");
    const controller = adopt(sessions);
    await painted(controller);
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(sessions.session.write).not.toHaveBeenCalled();
    await print(controller, sessions, "\x1b[6n");
    await vi.waitFor(() => expect(sessions.session.write).toHaveBeenCalledWith("\x1b[1;3R"));
  });

  it("answers a query whose last bytes came after the checkpoint", async () => {
    const sessions = new LiveSession("$ \x1b[6");
    const controller = adopt(sessions);
    await painted(controller);
    await print(controller, sessions, "n");
    await vi.waitFor(() => expect(sessions.session.write.mock.calls).toEqual([["\x1b[1;3R"]]));
  });

  it("keeps a checkpoint from rules, the clipboard, the bell and the activity mark", async () => {
    const fire = vi.fn<(handle: number, lines: string[]) => Promise<never[]>>(async () => []);
    const osc52Write = vi.fn<(id: string, payload: string) => Promise<never>>();
    const ring = vi.fn<() => void>();
    const onCommandEnded = vi.fn<() => void>();
    const sessions = new LiveSession(
      "ERROR old\r\n\x07\x1b]0;forged\x07\x1b]52;c;aGk=\x07\x1b]133;D;1\x07Continue? [y/N] ",
      { title: "build" },
    );
    const controller = adopt(sessions, {
      ring,
      onCommandEnded,
      triggers: {
        source: {
          prepare: async () => ({
            handle: 1,
            styles: [],
            triggers: [
              { name: "error", action: { kind: "notify" } },
              { name: "answer", action: { kind: "send", text: "y", enter: true } },
            ],
          }),
          fire,
        },
        fired: () => {},
      },
      clipboardGate: {
        osc52Write,
        osc52Read: vi.fn<() => Promise<never>>(),
        allowSession: vi.fn<() => Promise<never>>(),
        allowHost: vi.fn<() => Promise<never>>(),
      },
    });
    controller.setWatched(false);
    await painted(controller);
    // Longer than the wait before a send rule reads the cursor's line.
    await new Promise((resolve) => setTimeout(resolve, 600));
    expect(fire).not.toHaveBeenCalled();
    expect(osc52Write).not.toHaveBeenCalled();
    expect(ring).not.toHaveBeenCalled();
    expect(onCommandEnded).not.toHaveBeenCalled();
    expect(controller.title).toBe("build");
    expect(controller.getActivity()).toBe("idle");
    await print(controller, sessions, "n\r\nERROR new\r\n");
    await vi.waitFor(() =>
      expect(fire).toHaveBeenCalledWith(1, ["Continue? [y/N] n", "ERROR new"]),
    );
  });

  it("does not offer a password again at a prompt in the checkpoint", async () => {
    const sessions = new LiveSession("$ sudo ls\r\n[sudo] password for ops: ", {}, 40);
    const fillOffer = vi.fn<NonNullable<TerminalSession["fillOffer"]>>(async () => ({
      identity: "deploy",
      login: "ops@db",
    }));
    const fillPassword = vi.fn<NonNullable<TerminalSession["fillPassword"]>>(async () => {});
    sessions.extra = { fillOffer, fillPassword };
    const controller = adopt(sessions, {
      spec: { kind: "host", hostId: "db", label: "db", target: null },
    });
    await painted(controller);
    await new Promise((resolve) => setTimeout(resolve, 400));
    expect(fillOffer).not.toHaveBeenCalled();
    expect(controller.getFill()).toBeUndefined();
    expect(await controller.fillPassword()).toBe("none");
    const again = "\r\nSorry, try again.\r\n[sudo] password for ops: ";
    await print(controller, sessions, again);
    await vi.waitFor(() => expect(controller.getFill()?.kind).toBe("offer"));
    expect(await controller.fillPassword()).toBe("filled");
    // The backend counts from the session's first byte.
    expect(fillPassword).toHaveBeenCalledWith(40 + again.length);
  });

  it("opens what the tab opened when the backend does not know the session", async () => {
    const sessions = new LiveSession("");
    sessions.failures = [gone()];
    const spec: SessionSpec = { kind: "local", project: "notes" };
    const controller = adopt(sessions, { spec });
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(sessions.attached).toEqual([ID]);
    expect(sessions.opened).toEqual([spec]);
    expect(controller.keptSession).toBe("f".repeat(32));
  });

  it("asks for the same session again after any other failure, and starts none", async () => {
    const sessions = new LiveSession("still here");
    sessions.failures = [new SessionCommandError({ code: "internal", message: "try later" })];
    const controller = adopt(sessions);
    await vi.waitFor(() => expect(controller.status.kind).toBe("failed"));
    expect(controller.keptSession).toBe(ID);
    controller.retry();
    await painted(controller);
    expect(sessions.attached).toEqual([ID, ID]);
    expect(sessions.opened).toEqual([]);
    expect(screen(controller)).toEqual(["still here"]);
  });

  it("leaves a session that may still run when its tab closes, since nobody was asked", async () => {
    const sessions = new LiveSession("");
    sessions.failures = [new SessionCommandError({ code: "internal", message: "try later" })];
    const controller = adopt(sessions);
    await vi.waitFor(() => expect(controller.mayStillRun).toBe(true));
    controller.dispose();
    await controller.closed;
    expect(sessions.ended).toEqual([]);
  });

  it("ends a session that was still on its way when its tab closed", async () => {
    const sessions = new LiveSession("");
    let release!: () => void;
    const slow = new Promise<void>((resolve) => {
      release = resolve;
    });
    const attach = sessions.attach.bind(sessions);
    vi.spyOn(sessions, "attach").mockImplementation(async (...args) => {
      await slow;
      return attach(...args);
    });
    const controller = adopt(sessions);
    // Closing it asks first.
    expect(isLive(controller.status.kind)).toBe(true);
    controller.dispose();
    release();
    await controller.closed;
    expect(sessions.ended).toEqual([ID]);
  });

  it("types what was typed before a session was shown into it, once and in order", async () => {
    const sessions = new LiveSession("$ ");
    let release!: () => void;
    const slow = new Promise<void>((resolve) => {
      release = resolve;
    });
    const attach = sessions.attach.bind(sessions);
    vi.spyOn(sessions, "attach").mockImplementation(async (...args) => {
      await slow;
      return attach(...args);
    });
    const controller = adopt(sessions);
    await render(<TerminalView controller={controller} />);
    for (const key of "ls\r") controller.terminal.input(key);
    expect(written(sessions)).toBe("");
    release();
    await vi.waitFor(() => expect(written(sessions)).toBe("ls\r"));
    controller.terminal.input("x");
    await vi.waitFor(() => expect(written(sessions)).toBe("ls\rx"));
    expect(screen(controller)).toEqual(["$ "]);
  });

  it("gives what was typed to the new shell when there is no session any more", async () => {
    const sessions = new LiveSession("$ ");
    let fail!: () => void;
    const attach = vi
      .spyOn(sessions, "attach")
      .mockImplementation(() => new Promise((_resolve, reject) => (fail = () => reject(gone()))));
    const controller = adopt(sessions);
    controller.terminal.input("l");
    controller.terminal.input("s");
    // Ctrl+C drops what waits, as it would in the shell.
    controller.terminal.input("\u0003");
    controller.terminal.input("w");
    await vi.waitFor(() => expect(attach).toHaveBeenCalled());
    fail();
    await vi.waitFor(() => expect(written(sessions)).toBe("\u0003w"));
    expect(sessions.opened).toHaveLength(1);
  });

  it.each([
    ["its scrollback", (sessions: LiveSession) => sessions.scrollback("older")],
    [
      "the control of another device",
      (sessions: LiveSession) => sessions.events.onControl?.(true, 2, SIZE),
    ],
  ])("loses no key when %s comes before the session itself", async (_name, meanwhile) => {
    const sessions = new LiveSession("$ ");
    let reply!: () => void;
    const slow = new Promise<void>((resolve) => {
      reply = resolve;
    });
    const attach = sessions.attach.bind(sessions);
    vi.spyOn(sessions, "attach").mockImplementation(async (...args) => {
      const session = await attach(...args);
      await slow;
      return session;
    });
    const controller = adopt(sessions);
    controller.terminal.input("l");
    controller.terminal.input("s");
    await vi.waitFor(() => expect(screen(controller)).toEqual(["$ "]));
    controller.terminal.input("X");
    expect(written(sessions)).toBe("");
    meanwhile(sessions);
    reply();
    await vi.waitFor(() => expect(written(sessions)).toBe("lsX"));
    controller.terminal.input("Z");
    await vi.waitFor(() => expect(written(sessions)).toBe("lsXZ"));
  });

  it("answers a broadcast Ctrl+C once the session took it", async () => {
    const sessions = new LiveSession("$ ");
    const begin = sessions.begin;
    let paint!: () => void;
    sessions.begin = (events) => {
      const later = events.onScreenSnapshot!;
      begin({
        ...events,
        onScreenSnapshot: (...args) => {
          paint = () => later(...args);
        },
      });
    };
    const typed: string[] = [];
    sessions.extra = {
      writeAutomatic: async (data) => {
        typed.push(data);
        return { kind: "allowed" };
      },
    };
    const controller = adopt(sessions);
    await vi.waitFor(() => expect(controller.sessionId).toBe(ID));
    const input = new AutomaticInput(async () => ({ kind: "allowed" }));
    let answer: boolean | undefined;
    const sending = input
      .interrupt(controller, "Broadcast interrupt", () => controller.interrupt())
      .then((sent) => (answer = sent));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(answer).toBeUndefined();
    paint();
    await sending;
    expect(answer).toBe(true);
    expect(typed.join("") + written(sessions)).toBe("\u0003");
  });

  it("types nothing later when a session could not be shown", async () => {
    const sessions = new LiveSession("$ ");
    sessions.failures = [unlisted()];
    const controller = adopt(sessions);
    controller.terminal.input("rm");
    await vi.waitFor(() => expect(controller.mayStillRun).toBe(true));
    controller.retry();
    await painted(controller);
    controller.terminal.input("x");
    await vi.waitFor(() => expect(written(sessions)).toBe("x"));
  });

  it("shows how a session ended unwatched, and closes it with the tab", async () => {
    const sessions = new LiveSession("bye");
    const begin = sessions.begin;
    sessions.begin = (events) => {
      begin(events);
      events.onExit(3, false, 0);
    };
    const controller = adopt(sessions);
    await vi.waitFor(() => expect(controller.status).toMatchObject({ kind: "exited", code: 3 }));
    await vi.waitFor(() => expect(screen(controller)).toEqual(["bye"]));
    // Another page shows the same end.
    await vi.waitFor(() => expect(controller.keptSession).toBe(ID));
    expect(sessions.session.close).not.toHaveBeenCalled();
    controller.dispose();
    await controller.closed;
    expect(sessions.session.close).toHaveBeenCalledOnce();
  });

  it("leaves the full-screen program's screen when the connection went unwatched", async () => {
    const sessions = new LiveSession("$ vim\r\n\x1b[?1049h\x1b[HFILE");
    const begin = sessions.begin;
    sessions.begin = (events) => {
      begin(events);
      events.onExit(null, true, 0);
    };
    const controller = adopt(sessions, { spec: { kind: "telnet", hostId: "sw", label: "sw" } });
    await vi.waitFor(() =>
      expect(controller.status).toMatchObject({ kind: "failed", afterLoss: true }),
    );
    await vi.waitFor(() => expect(controller.terminal.buffer.active.type).toBe("normal"));
    expect(screen(controller)).toContain("[connection lost]");
    expect(screen(controller)[0]).toBe("$ vim");
  });

  it("may go on from a blank screen when the backend cannot draw its own", async () => {
    const sessions = new LiveSession("unused", SHELL);
    const { begin } = sessions;
    sessions.begin = (events) =>
      begin({ ...events, onScreenSnapshot: () => events.onScreenGap?.() });
    sessions.extra = {
      recoverScreen: async () => {
        throw new SessionCommandError({ code: "unavailable", message: "too much to draw" });
      },
    };
    const controller = adopt(sessions);
    await vi.waitFor(() => expect(controller.getCheckpointUnavailable()).toBe(true));
    expect(controller.getScreenGap()).toBe(true);
    controller.resumeLiveOutput();
    await painted(controller);
    expect(controller.getScreenGap()).toBe(false);
    await print(controller, sessions, "on it goes");
    expect(screen(controller)[0]).toBe("on it goes");
  });

  it("offers no new agent it cannot start when a remote agent's connection goes", async () => {
    const sessions = new LiveSession("working");
    const controller = adopt(sessions, {
      spec: { kind: "plain-agent", label: "Codex", hostId: "web", hostLabel: "web" },
    });
    await painted(controller);
    sessions.events.onExit(null, true, 0);
    expect(controller.hasPlainAgentRequest).toBe(false);
    expect(controller.status).toEqual({ kind: "exited", code: null, lost: true });
  });

  it("looks at once for an agent that runs in its shell", async () => {
    const sessions = new LiveSession("$ claude\r\n");
    sessions.extra = {
      foreground: vi.fn<NonNullable<TerminalSession["foreground"]>>(async () => ({
        running: true,
        agent: "claude-code",
      })),
    };
    const controller = adopt(sessions);
    await painted(controller);
    await vi.waitFor(() => expect(sessions.extra.foreground).toHaveBeenCalled(), 5000);
    expect(sessions.session.write).not.toHaveBeenCalled();
  });

  it("ends the session when its tab closes before the attach is answered", async () => {
    const sessions = new LiveSession("late");
    let answer: (() => void) | undefined;
    const attach = sessions.attach.bind(sessions);
    sessions.attach = async (id, events) => {
      await new Promise<void>((resolve) => {
        answer = resolve;
      });
      return attach(id, events);
    };
    const controller = adopt(sessions);
    await vi.waitFor(() => expect(answer).toBeDefined());
    controller.dispose();
    answer!();
    await controller.closed;
    expect(sessions.session.close.mock.calls.length + sessions.ended.length).toBeGreaterThan(0);
    expect(sessions.opened).toEqual([]);
  });

  it("numbers commands on after a second checkpoint inside a full-screen program", async () => {
    const recorded: RecordedCommand[] = [];
    const sessions = new LiveSession("$ vim\r\n\x1b[?1049h\x1b[HFILE", {
      ...SHELL,
      marks: [...SHELL.marks!, mark("C", [3, 0], 1000)],
    });
    const controller = adopt(sessions, {
      beginRecord: () => (entry) => {
        recorded.push(entry);
      },
    });
    await painted(controller);
    sessions.events.onScreenGap?.();
    sessions.events.onScreenSnapshot?.(SIZE, "$ vim\r\n\x1b[?1049h\x1b[HAGAIN", [], sessions.at);
    await painted(controller);
    await print(
      controller,
      sessions,
      "\x1b[?1049l\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07ls",
    );
    controller.type("\r");
    await vi.waitFor(() => expect(sessions.session.write).toHaveBeenCalled());
    await print(controller, sessions, "\r\n\x1b]133;C\x07x\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ ");
    // Seven, `make`, `vim`, then this one.
    await vi.waitFor(() => expect(recorded.at(-1)?.mark?.ordinal).toBe(10));
  });

  it("says that a terminal of this computer does not answer", async () => {
    const sessions = new LiveSession("$ ");
    const controller = adopt(sessions);
    const view = await render(<TerminalView controller={controller} />);
    await painted(controller);
    sessions.events.onAway?.(true);
    await vi.waitFor(() => expect(controller.status.kind).toBe("away"));
    expect(controller.inputLocked).toBe(true);
    const bar = view.getByTestId("cached-terminal");
    expect(bar.element().textContent).toContain("Input is locked until this session answers");
    expect(bar.element().textContent).not.toContain("host");
    expect(view.getByRole("button", { name: "Reconnect host" }).query()).toBeNull();
    sessions.events.onAway?.(false);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
  });

  it("offers a new shell where one was lost, below what it showed", async () => {
    const sessions = new LiveSession("$ make\r\ndone\r\n");
    const specChanged = vi.fn<() => void>();
    const spec: SessionSpec = { kind: "local", project: "home", folder: "/work" };
    const controller = adopt(sessions, { spec, specChanged });
    const view = await render(<TerminalView controller={controller} />);
    await painted(controller);
    expect(view.getByRole("button", { name: "Start new shell" }).query()).toBeNull();
    sessions.events.onExit(null, true);
    const button = view.getByRole("button", { name: "Start new shell" });
    await button.click();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    // The same folder, and never the old session again.
    expect(sessions.opened).toEqual([spec]);
    expect(sessions.attached).toEqual([ID]);
    expect(controller.keptSession).toBe("f".repeat(32));
    await print(controller, sessions, "$ ");
    const shown = screen(controller);
    expect(shown.slice(0, 2)).toEqual(["$ make", "done"]);
    expect(shown.filter((line) => line !== "").slice(2)).toEqual(["[new shell]", "$ "]);
    expect(button.query()).toBeNull();
  });

  it.each([1, SIZE.rows - 3, 3 * SIZE.rows])(
    "starts a kept shell on an empty screen below %i lines of the lost one",
    async (count) => {
      const lines = Array.from({ length: count }, (_, n) => `old ${n}`);
      const sessions = new LiveSession(`${lines.join("\r\n")}\r\n`);
      const controller = adopt(sessions);
      await painted(controller);
      const kept = screen(controller);
      sessions.events.onExit(null, true);
      await vi.waitFor(() => expect(controller.offersNewShell).toBe(true));
      const open = sessions.open.bind(sessions);
      vi.spyOn(sessions, "open").mockImplementation(async (spec, size, events) => {
        const opened = await open(spec, size, events);
        events.onAnswered?.();
        sessions.at = 0;
        // Its holder counts the rows from the top of an empty screen.
        sessions.print("$ ");
        return opened;
      });
      controller.startNewShell();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
      const { active } = controller.terminal.buffer;
      expect([active.cursorY, active.cursorX]).toEqual([0, 2]);
      // Every old line is above, once, with no gap before the new shell.
      expect(screen(controller).filter((line) => line !== "")).toEqual([
        ...kept,
        "[new shell]",
        "$ ",
      ]);
      expect(active.baseY).toBe(screen(controller).length - 1);
    },
  );

  it("leaves the screen alone when the session is found again", async () => {
    const sessions = new LiveSession("$ make\r\ndone\r\n");
    const begin = sessions.begin;
    sessions.begin = (events) => {
      events.onAnswered?.();
      begin(events);
    };
    sessions.failures = [unlisted()];
    const controller = adopt(sessions);
    await vi.waitFor(() => expect(controller.mayStillRun).toBe(true));
    controller.retry();
    await painted(controller);
    expect(screen(controller)).toEqual(["$ make", "done"]);
    expect(controller.terminal.buffer.active.baseY).toBe(0);
  });

  it("sends what is typed while the new shell starts to it alone, in order", async () => {
    const sessions = new LiveSession("\u001b[?1004h$ ");
    const controller = adopt(sessions);
    await render(<TerminalView controller={controller} />);
    await painted(controller);
    sessions.events.onExit(null, true);
    await vi.waitFor(() => expect(controller.offersNewShell).toBe(true));
    sessions.session.write.mockClear();
    let release!: () => void;
    const held = new Promise<void>((resolve) => {
      release = resolve;
    });
    const open = sessions.open.bind(sessions);
    const writes: string[] = [];
    vi.spyOn(sessions, "open").mockImplementation(async (...args) => {
      const opened = await open(...args);
      await held;
      return {
        ...opened,
        write: async (data: string) => {
          writes.push(data);
        },
      };
    });
    controller.startNewShell();
    controller.terminal.input("l");
    controller.terminal.input("s");
    controller.terminal.input("\r");
    expect(writes).toEqual([]);
    release();
    await vi.waitFor(() => expect(writes.join("")).toBe("ls\r"));
    expect(written(sessions)).toBe("");
  });

  it("opens the new shell in the folder that its project has now", async () => {
    const sessions = new LiveSession("$ ");
    sessions.failures = [unlisted()];
    const controller = adopt(sessions, { spec: { kind: "local", project: "home" } });
    await vi.waitFor(() => expect(controller.mayStillRun).toBe(true));
    const open = vi.spyOn(sessions, "open").mockImplementation(async () => {
      throw new SessionCommandError({ code: "folder_unavailable", message: "no such folder" });
    });
    controller.startNewShell();
    await vi.waitFor(() => expect(controller.status).toMatchObject({ projectFolder: true }));
    open.mockRestore();
    controller.retryInProjectFolder();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(sessions.attached).toEqual([ID]);
    expect(sessions.opened).toHaveLength(1);
  });

  it("keeps the folder of the old session when it is found after all", async () => {
    const sessions = new LiveSession("$ ");
    sessions.failures = [unlisted()];
    const spec: SessionSpec = { kind: "local", project: "home", folder: "/gone" };
    const controller = adopt(sessions, { spec });
    await vi.waitFor(() => expect(controller.mayStillRun).toBe(true));
    vi.spyOn(sessions, "open").mockImplementation(async () => {
      throw new SessionCommandError({ code: "folder_unavailable", message: "no such folder" });
    });
    controller.startNewShell();
    await vi.waitFor(() => expect(controller.status).toMatchObject({ projectFolder: true }));
    const confirmed = vi.fn<() => void>();
    controller.retryInFolder("/also-gone", confirmed);
    await vi.waitFor(() => expect(controller.status).toMatchObject({ projectFolder: true }));
    controller.retry();
    await painted(controller);
    expect(controller.keptSession).toBe(ID);
    expect(controller.spec).toEqual(spec);
    expect(confirmed).not.toHaveBeenCalled();
  });

  it("asks before it opens a shell beside one that may still run", async () => {
    const sessions = new LiveSession("$ ");
    sessions.failures = [unlisted(), unlisted()];
    const controller = adopt(sessions);
    const view = await render(<TerminalView controller={controller} />);
    const retry = view.getByRole("button", { name: "Retry" });
    await retry.click();
    await vi.waitFor(() => expect(sessions.attached).toHaveLength(2));
    await expect.element(view.getByText("It may still run.")).toBeVisible();
    expect(sessions.opened).toEqual([]);
    await retry.click();
    await painted(controller);
    expect(sessions.opened).toEqual([]);
    expect(controller.status.kind).toBe("running");
  });

  it("still knows the session that may run when no new shell opens", async () => {
    const sessions = new LiveSession("$ ");
    sessions.failures = [unlisted()];
    const controller = adopt(sessions);
    const view = await render(<TerminalView controller={controller} />);
    const open = vi.spyOn(sessions, "open").mockImplementation(async () => {
      expect(controller.keptSession).toBe(ID);
      throw new SessionCommandError({ code: "folder_unavailable", message: "no such folder" });
    });
    await view.getByRole("button", { name: "Start new shell" }).click();
    await expect.element(view.getByText("no such folder")).toBeVisible();
    expect(controller.keptSession).toBe(ID);
    open.mockRestore();
    await view.getByRole("button", { name: "Retry" }).click();
    await painted(controller);
    expect(sessions.opened).toEqual([]);
    expect(controller.status.kind).toBe("running");
  });

  it("opens the new shell in another folder when its own is gone", async () => {
    const sessions = new LiveSession("$ ");
    sessions.failures = [unlisted()];
    const controller = adopt(sessions, {
      spec: { kind: "local", project: "home", folder: "/gone" },
    });
    await vi.waitFor(() => expect(controller.mayStillRun).toBe(true));
    const open = vi.spyOn(sessions, "open").mockImplementation(async () => {
      throw new SessionCommandError({ code: "folder_unavailable", message: "no such folder" });
    });
    controller.startNewShell();
    await vi.waitFor(() => expect(controller.status).toMatchObject({ projectFolder: true }));
    open.mockRestore();
    const confirmed = vi.fn<() => void>();
    expect(controller.retryInFolder("/there", confirmed)).toBeUndefined();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(confirmed).toHaveBeenCalledOnce();
    expect(sessions.opened).toMatchObject([{ kind: "local", folder: "/there" }]);
    expect(sessions.attached).toEqual([ID]);
  });

  it("offers only to look again for a shell on a host that may still run", async () => {
    const sessions = new LiveSession("$ ");
    sessions.failures = [unlisted()];
    const controller = adopt(sessions, {
      spec: { kind: "host", hostId: "db", label: "db", target: null },
    });
    const view = await render(<TerminalView controller={controller} />);
    await expect.element(view.getByText("It may still run.")).toBeVisible();
    expect(view.getByRole("button", { name: "Start new shell" }).query()).toBeNull();
    await view.getByRole("button", { name: "Retry" }).click();
    await painted(controller);
    expect(sessions.opened).toEqual([]);
    expect(controller.status.kind).toBe("running");
  });

  it("goes on saying that it records while its host is out of reach", async () => {
    const sessions = new LiveSession("$ ");
    const controller = adopt(sessions);
    await painted(controller);
    const recording = {
      id: "r1",
      title: "Terminal",
      host: null,
      project: null,
      session: ID,
      startedMs: 1,
      durationMs: null,
      bytes: null,
      truncated: false,
      complete: false,
    };
    controller.setRecording(recording);
    sessions.events.onAway?.(true);
    await vi.waitFor(() => expect(controller.status.kind).toBe("away"));
    expect(controller.getRecording()).toBe(recording);
    sessions.events.onAway?.(false);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(controller.getRecording()).toBe(recording);
    sessions.events.onExit(0, false);
    await vi.waitFor(() => expect(controller.status.kind).toBe("exited"));
    expect(controller.getRecording()).toBeUndefined();
  });

  it("waits with its session for a host that is out of reach, and goes on", async () => {
    const reconnect = vi.fn<HostLinkClient["reconnect"]>(async () => {});
    let publish: ((link: LinkView) => void) | undefined;
    const hostLinks: HostLinkClient = {
      subscribe(_id, status) {
        publish = status;
        return () => {};
      },
      reconnect,
      cancel: async () => {},
      async disable() {},
    };
    const spec: SessionSpec = {
      kind: "host",
      hostId: "db",
      label: "Database",
      target: { destination: { user: "ops", host: "db", port: 22 }, route: { kind: "direct" } },
    };
    const sessions = new LiveSession("$ ");
    const begin = sessions.begin;
    // The app started again before the host could be reached.
    sessions.begin = (events) => {
      events.onAnswered?.();
      events.onAway?.(true);
      begin(events);
    };
    const controller = adopt(sessions, { spec, hostLinks, openFresh: () => {} });
    const view = await render(<TerminalView controller={controller} />);
    await vi.waitFor(() => expect(controller.status.kind).toBe("away"));
    // It is no lost session: quitting keeps it and closing it would end it.
    expect(controller.outlivesApp).toBe(true);
    expect(isLive(controller.status.kind)).toBe(true);
    expect(controller.inputLocked).toBe(true);
    const bar = view.getByTestId("cached-terminal");
    expect(bar.element().textContent).toContain("This session was running on its host then");
    expect(view.getByRole("button", { name: "New terminal" }).query()).toBeNull();
    publish?.({
      kind: "status",
      connection: { kind: "unreachable", sinceMs: null, class: "networkOrDns", reason: "no route" },
      freshness: { kind: "neverRead" },
      unconfirmed: null,
    });
    await view.getByRole("button", { name: "Reconnect host" }).click();
    expect(reconnect).toHaveBeenCalledOnce();

    sessions.events.onAway?.(false);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(view.getByTestId("cached-terminal").query()).toBeNull();
    await print(controller, sessions, "back");
    expect(screen(controller)).toEqual(["$ back"]);
    controller.type("x");
    await vi.waitFor(() => expect(sessions.session.write).toHaveBeenCalledWith("x"));
    expect(sessions.opened).toEqual([]);

    // Out of reach once more, and then its host says that it is over.
    sessions.events.onAway?.(true);
    await vi.waitFor(() => expect(controller.status.kind).toBe("away"));
    sessions.events.onExit(4, false);
    await vi.waitFor(() => expect(controller.status).toEqual({ kind: "exited", code: 4 }));
  });

  it("waits with an agent for its host, and says when that has it no more", async () => {
    const reconnect = vi.fn<HostLinkClient["reconnect"]>(async () => {});
    const subscribe = vi.fn<HostLinkClient["subscribe"]>(() => () => {});
    const hostLinks: HostLinkClient = {
      subscribe,
      reconnect,
      cancel: async () => {},
      async disable() {},
    };
    const spec: SessionSpec = {
      kind: "plain-agent",
      label: "Codex",
      hostId: "db",
      hostLabel: "Database",
    };
    const sessions = new LiveSession("> ");
    const begin = sessions.begin;
    sessions.begin = (events) => {
      events.onAnswered?.();
      begin(events);
    };
    const controller = adopt(sessions, { spec, hostLinks });
    const view = await render(<TerminalView controller={controller} />);
    await painted(controller);
    expect(subscribe).not.toHaveBeenCalled();
    sessions.events.onAway?.(true);
    await vi.waitFor(() => expect(controller.status.kind).toBe("away"));
    expect(subscribe.mock.calls[0]?.[0]).toBe("db");
    controller.reconnectNow();
    expect(reconnect.mock.calls[0]?.[0]).toBe("db");
    expect(controller.outlivesApp).toBe(true);
    sessions.events.onExit(null, true);
    await vi.waitFor(() =>
      expect(controller.status).toEqual({ kind: "exited", code: null, lost: true }),
    );
    expect(view.getByTestId("cached-terminal").query()).toBeNull();
    await vi.waitFor(() => expect(screen(controller).at(-1)).toBe("[session lost]"));
  });

  it("says that a kept session is gone, not that its connection ended it", async () => {
    const spec: SessionSpec = {
      kind: "host",
      hostId: "db",
      label: "Database",
      target: { destination: { user: "ops", host: "db", port: 22 }, route: { kind: "direct" } },
    };
    const sessions = new LiveSession("$ ");
    const begin = sessions.begin;
    sessions.begin = (events) => {
      events.onAnswered?.();
      begin(events);
    };
    const controller = adopt(sessions, { spec });
    const view = await render(<TerminalView controller={controller} />);
    await painted(controller);
    sessions.events.onExit(null, true);
    await vi.waitFor(() => expect(controller.status.kind).toBe("cached"));
    expect(view.getByTestId("cached-terminal").element().textContent).toContain(
      "can no longer be found on its host",
    );
    expect(isLive(controller.status.kind)).toBe(false);
  });

  it("takes the size of the view that comes to show it", async () => {
    const sessions = new LiveSession("$ ");
    const controller = adopt(sessions);
    await painted(controller);
    await render(<TerminalView controller={controller} className="h-[300px] w-[600px]" />);
    await vi.waitFor(() => expect(sessions.session.resize).toHaveBeenCalled());
    expect(sessions.session.resize.mock.calls.at(-1)?.[0]).not.toEqual(SIZE);
    expect(sessions.attached).toEqual([ID]);
  });

  it.each([
    ["before", "dom"],
    ["after", "dom"],
    ["before", "webgl"],
    ["after", "webgl"],
  ] as const)(
    "tells its program one size when it is shown again (view %s the screen, %s)",
    async (order, renderer) => {
      // The app's frame measures itself first and gives its side panels their
      // room then. A program that is told both sizes draws its screen twice,
      // and some clear what was above it. The cells of the two renderers differ
      // too, and WebGL comes later.
      function Frame() {
        const [measured, setMeasured] = useState(false);
        useLayoutEffect(() => setMeasured(true), []);
        return (
          <div style={{ width: measured ? 400 : 900, height: 300 }}>
            <TerminalView controller={controller} className="h-full w-full" />
          </div>
        );
      }
      const sessions = new LiveSession("$ ");
      const controller = adopt(sessions, { renderer });
      if (order === "after") await painted(controller);
      await render(<Frame />);
      await painted(controller);
      // Its own size again is no change for the program.
      const changes = () =>
        sessions.session.resize.mock.calls
          .map(([size]) => size.cols)
          .filter((cols) => cols !== SIZE.cols);
      await expect.poll(() => controller.rendererKind).toBe(renderer);
      await vi.waitFor(() => expect(changes()).not.toEqual([]));
      await new Promise((settled) => setTimeout(settled, 200));
      expect(new Set(changes()).size).toBe(1);
      expect(changes()[0]).toBeLessThan(SIZE.cols);
    },
  );

  it.each(["shown", "not shown", "in no layout"] as const)(
    "never tells a size of its own making to a host that answers late (%s)",
    async (where) => {
      // The session of a host starts with a size nobody chose, until the host
      // says what its terminal has. The program must not hear of that one.
      const sessions = new LiveSession("");
      const controller = adopt(sessions, { renderer: "dom" });
      if (where !== "not shown")
        await render(
          <div
            style={{
              width: 800,
              height: 300,
              ...(where === "in no layout" && { display: "none" }),
            }}
          >
            <TerminalView controller={controller} className="h-full w-full" />
          </div>,
        );
      await painted(controller);
      const real = { cols: 90, rows: 38 };
      sessions.events.onGrid?.(real);
      sessions.events.onScreenSnapshot?.(real, "one\r\ntwo", [], sessions.at, {
        fresh: true,
        rows: "\u001bc",
      });
      await expect.poll(() => controller.terminal.rows).toBe(real.rows);
      await new Promise((settled) => setTimeout(settled, 200));
      const told = sessions.session.resize.mock.calls.map(([size]) => size);
      expect(told).not.toContainEqual(SIZE);
    },
  );

  it.each([
    ["alone", undefined],
    ["with rows above", { fresh: true, rows: "\u001bc" }],
    ["with missed rows", { fresh: false, rows: "missed\r\n" }],
  ] as const)(
    "tells its program nothing when its screen comes again in the same size (%s)",
    async (_, above) => {
      // The notice that the screen is out of sync takes a row from the pane
      // until the new screen is painted.
      const sessions = new LiveSession("$ ");
      const controller = adopt(sessions, { renderer: "dom" });
      await render(
        <div style={{ width: 800, height: 300 }}>
          <TerminalView controller={controller} className="h-full w-full" />
        </div>,
      );
      await painted(controller);
      await vi.waitFor(() => expect(sessions.session.resize).toHaveBeenCalled());
      const size = sessions.session.resize.mock.lastCall![0];
      sessions.events.onGrid?.(size);
      await expect.poll(() => controller.terminal.rows).toBe(size.rows);
      sessions.session.resize.mockClear();

      sessions.events.onScreenSnapshot?.(size, "again", [], sessions.at, above);
      await expect.poll(() => screen(controller).join("\n")).toContain("again");
      await new Promise((settled) => setTimeout(settled, 200));
      expect(sessions.session.resize).not.toHaveBeenCalled();
    },
  );

  it("fits its columns again when the WebGL renderer goes", { timeout: 10_000 }, async () => {
    const sessions = new LiveSession("$ ");
    const controller = adopt(sessions, { renderer: "webgl" });
    const view = await render(
      <div style={{ width: 800, height: 300 }}>
        <TerminalView controller={controller} className="h-full w-full" />
      </div>,
    );
    await expect.poll(() => controller.rendererKind).toBe("webgl");
    const told = () => sessions.session.resize.mock.lastCall?.[0];
    await vi.waitFor(() => expect(told()).toBeDefined());
    const before = told();
    const gl = [...view.container.querySelectorAll("canvas")]
      .map((canvas) => canvas.getContext("webgl2"))
      .find((context) => context !== null);
    gl?.getExtension("WEBGL_lose_context")?.loseContext();
    // The addon waits 3 s for the context to come back before giving it up.
    await expect.poll(() => controller.rendererKind, { timeout: 5000 }).toBe("dom");
    await vi.waitFor(() => expect(told()).not.toEqual(before));

    // The program's terminal follows, and nothing is out of sight.
    const size = told()!;
    sessions.events.onGrid?.(size);
    await expect.poll(() => controller.terminal.cols).toBe(size.cols);
    const rows = view.container.querySelector(".xterm-screen")!.getBoundingClientRect();
    const pane = view.container.firstElementChild!.getBoundingClientRect();
    expect(rows.right).toBeLessThanOrEqual(pane.right);
  });

  it("tells its program no size while its pane is not displayed", async () => {
    const sessions = new LiveSession("$ ");
    const controller = adopt(sessions, { renderer: "webgl" });
    await render(
      <div style={{ display: "none" }}>
        <TerminalView controller={controller} className="h-full w-full" />
      </div>,
    );
    await expect.poll(() => controller.rendererKind).toBe("webgl");
    await new Promise((settled) => setTimeout(settled, 200));
    for (const [size] of sessions.session.resize.mock.calls)
      expect([size.cols, size.rows].every(Number.isFinite)).toBe(true);
  });
});
