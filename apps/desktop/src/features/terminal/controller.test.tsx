// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import inputModes from "../../../../../ci/fixtures/terminal/input-modes-checkpoint.json";
import { render } from "vitest-browser-react";

import {
  type AgentStartView,
  type GridSize,
  type HerdrScreen,
  type ConnectionView,
  type FreshnessView,
  type HostLinkClient,
  type LinkView,
  type HostRuntimeView,
  type SessionClient,
  SessionCommandError,
  type SessionEvents,
  type SessionSpec,
  type TerminalSession,
} from "@/ipc/index.ts";
import type { ZmodemClient, ZmodemView } from "@/ipc/zmodem.ts";

// The app's styles, so views get the layout they have in the app; without
// them a pane takes its size from the terminal inside it.
import "@/app/styles.css";

import { observedAt } from "@/features/hosts/host-status.ts";
import { loadKeymap } from "@/features/keymap/editing.ts";

import { ACK_THRESHOLD_BYTES } from "./ack-batcher.ts";
import { TerminalController } from "./controller.ts";
import { windowsAdapterName } from "./renderer.ts";
import type { PathSource } from "@/features/complete/path-suggestions.ts";
import { mostUrgent } from "./activity.ts";
import { OutputScheduler } from "./output-scheduler.ts";
import type { RecordedCommand } from "./recorder.ts";
import { ZmodemHub, SETTLE } from "./zmodem.ts";
import { TerminalView } from "./TerminalView.tsx";

/** A session client the test drives by hand. */
class FakeSessions implements SessionClient {
  opened: { spec: SessionSpec; size: GridSize; events: SessionEvents }[] = [];
  session = {
    id: 1,
    write: vi.fn<TerminalSession["write"]>(async () => {}),
    writeReply: vi.fn<(data: string) => Promise<void>>(async () => {}),
    writeBytes: vi.fn<TerminalSession["writeBytes"]>(async () => {}),
    resize: vi.fn<TerminalSession["resize"]>(async () => {}),
    acknowledge: vi.fn<TerminalSession["acknowledge"]>(async () => {}),
    close: vi.fn<TerminalSession["close"]>(async () => {}),
  } satisfies TerminalSession;
  #resolve: ((session: TerminalSession) => void) | undefined;
  #reject: ((error: unknown) => void) | undefined;

  open(spec: SessionSpec, size: GridSize, events: SessionEvents): Promise<TerminalSession> {
    this.opened.push({ spec, size, events });
    return new Promise((resolve, reject) => {
      this.#resolve = resolve;
      this.#reject = reject;
    });
  }

  resolveOpen(session: TerminalSession = this.session) {
    this.#resolve?.(session);
  }

  rejectOpen(error: unknown) {
    this.#reject?.(error);
  }

  get events(): SessionEvents {
    const latest = this.opened.at(-1);
    if (!latest) throw new Error("no session opened");
    return latest.events;
  }
}

/** A promise the test settles by hand. */
function deferred() {
  let resolve!: () => void;
  const promise = new Promise<void>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

const bytes = (length: number) => new Uint8Array(length).fill(0x61);
const sshTo = (host: string): SessionSpec => ({
  kind: "host",
  hostId: host,
  label: host,
  target: { destination: { user: "ops", host, port: 22 }, route: { kind: "direct" } },
});
const offline = () =>
  new SessionCommandError({ code: "connect_failed", message: "no route to host" });
const controllers: TerminalController[] = [];

function setup(options: ConstructorParameters<typeof TerminalController>[1] = {}) {
  const sessions = new FakeSessions();
  const controller = new TerminalController(sessions, options);
  controllers.push(controller);
  return { sessions, controller };
}

async function mount(controller: TerminalController) {
  return render(<TerminalView controller={controller} className="h-[300px] w-[600px]" />);
}

/**
 * A pane to `host`, connected: over SSH, or over Telnet, the one kind a lost
 * connection leaves failed until the user retries (a saved SSH host's pane
 * keeps its screen cached instead).
 */
async function running(host: string, over: "ssh" | "telnet" = "ssh") {
  const spec: SessionSpec =
    over === "ssh" ? sshTo(host) : { kind: "telnet", hostId: host, label: host };
  const { sessions, controller } = setup({ spec });
  await mount(controller);
  sessions.resolveOpen();
  await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
  return { sessions, controller };
}

/** A custom property as the document root resolves it. */
const css = (name: string) =>
  getComputedStyle(document.documentElement).getPropertyValue(name).trim();

afterEach(() => {
  for (const controller of controllers.splice(0)) {
    controller.dispose();
  }
});

describe("TerminalController with TerminalView", () => {
  it("keeps a watching terminal read-only until the host confirms Take control", async () => {
    const { sessions, controller } = setup();
    const view = await mount(controller);
    const other = await running("other");
    const grant = deferred();
    const takeControl = vi
      .fn<NonNullable<TerminalSession["takeControl"]>>()
      .mockRejectedValueOnce(new Error("Input is still in flight"))
      .mockImplementation(() => grant.promise);
    sessions.events.onControl?.(false, 1);
    sessions.resolveOpen({ ...sessions.session, takeControl });
    const button = view.getByRole("button", { name: "Take control" });
    await expect.element(button).toBeVisible();
    expect(button.element().parentElement?.hasAttribute("data-block-obstacle")).toBe(true);
    controller.type("watcher");
    expect(sessions.session.write).not.toHaveBeenCalled();
    await button.click();
    await expect.element(view.getByText("Input is still in flight")).toBeVisible();
    await button.click();
    await expect.element(button).toBeDisabled();
    expect(takeControl.mock.calls).toEqual([[1], [1]]);
    // A different peer obtains the grant while the previous click is pending.
    sessions.events.onControl?.(false, 2);
    grant.resolve();
    await expect.element(button).toBeEnabled();
    expect(controller.inputLocked).toBe(true);
    sessions.session.resize.mockClear();
    await button.click();
    other.controller.focus();
    sessions.events.onControl?.(true, 3);
    sessions.events.onControl?.(false, 2);
    await expect.element(button).not.toBeInTheDocument();
    expect(other.controller.terminal.textarea).toBe(document.activeElement);
    expect(sessions.session.resize.mock.calls).toEqual([
      [{ cols: controller.terminal.cols, rows: controller.terminal.rows }],
    ]);
    controller.type("ours");
    await expect.poll(() => sessions.session.write.mock.calls).toEqual([["ours"]]);
    expect(other.sessions.session.write).not.toHaveBeenCalled();
  });

  it("keeps cursor-addressed output in the host grid when a watching viewport refits", async () => {
    const { sessions, controller } = setup();
    const view = await mount(controller);
    const control = sessions.events.onControl!;
    control(false, 1, { cols: 120, rows: 40 });
    sessions.resolveOpen();
    await expect.element(view.getByRole("button", { name: "Take control" })).toBeVisible();
    // A remount and a layout resize both normally fit the view to the local screen.
    const host = view.getByTestId("terminal-host").element();
    if (!(host instanceof HTMLElement)) throw new Error("Expected the terminal host");
    controller.detach();
    host.style.width = "320px";
    controller.attach(host);
    await new Promise<void>((done) =>
      requestAnimationFrame(() => requestAnimationFrame(() => done())),
    );
    expect([controller.terminal.cols, controller.terminal.rows]).toEqual([120, 40]);
    sessions.events.onOutput(new TextEncoder().encode("\x1b[30;90HA\x1b[35;110HB"));
    const cell = (row: number, col: number) =>
      controller.terminal.buffer.active
        .getLine(row - 1)
        ?.getCell(col - 1)
        ?.getChars();
    await expect.poll(() => [cell(30, 90), cell(35, 110)]).toEqual(["A", "B"]);
    control(false, 1, { cols: 130, rows: 45 });
    sessions.events.onOutput(new TextEncoder().encode("\x1b[44;129HC"));
    await expect.poll(() => cell(44, 129)).toBe("C");
    expect(sessions.session.resize).not.toHaveBeenCalled();
  });

  it("parses bytes between 120, 80 and 120-column writer acknowledgements in order", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    const events = sessions.events;
    const { onGrid, onControl } = events;
    onGrid?.({ cols: 120, rows: 40 });
    onControl?.(false, 1, { cols: 120, rows: 40 });
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const encoder = new TextEncoder();
    events.onOutput(encoder.encode("\x1b[1;99HA"));
    onGrid?.({ cols: 80, rows: 40 });
    events.onOutput(encoder.encode("\x1b[2;100HB"));
    onGrid?.({ cols: 120, rows: 40 });
    // A coalesced role snapshot cannot overtake either batch of VT data.
    onControl?.(false, 1, { cols: 120, rows: 40 });
    events.onOutput(encoder.encode("\x1b[3;100HC"));
    const cell = (line: number, col: number) =>
      controller.terminal.buffer.active
        .getLine(line - 1)
        ?.getCell(col - 1)
        ?.getChars();
    await expect.poll(() => [cell(2, 80), cell(2, 100), cell(3, 100)]).toEqual(["B", "", "C"]);
    expect(sessions.session.resize).not.toHaveBeenCalled();
  });

  it("clamps the alternate screen cursor through adjacent shrink and grow frames", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    const events = sessions.events;
    const wide = { cols: 120, rows: 40 };
    events.onGrid?.(wide);
    events.onControl?.(false, 1, wide);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const encoder = new TextEncoder();
    events.onOutput(encoder.encode("\x1b[?1049h\x1b[1;110H"));
    events.onGrid?.({ cols: 80, rows: 40 });
    events.onGrid?.(wide);
    events.onOutput(encoder.encode("X"));
    const line = () => controller.terminal.buffer.active.getLine(0);
    await expect.poll(() => line()?.getCell(79)?.getChars()).toBe("X");
    expect(line()?.getCell(109)?.getChars()).toBe("");
    expect(controller.terminal.buffer.active.type).toBe("alternate");
    expect(controller.terminal.cols).toBe(120);
  });

  it("locks input on a grid backlog gap and accepts a fresh connection after exit", async () => {
    const { sessions, controller } = setup({ spec: { kind: "telnet", hostId: "a", label: "a" } });
    const view = await mount(controller);
    const old = sessions.events;
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    old.onOutput(new TextEncoder().encode("A"));
    old.onGrid?.({ cols: 110, rows: 40 });
    old.onOutput(bytes(ACK_THRESHOLD_BYTES));
    for (let i = 0; i < 256; i++) old.onGrid?.({ cols: i % 2 ? 80 : 120, rows: 40 });
    old.onOutput(new TextEncoder().encode("DISCARDED"));
    expect(sessions.session.acknowledge).toHaveBeenCalledWith(ACK_THRESHOLD_BYTES);
    old.onOutput(bytes(ACK_THRESHOLD_BYTES));
    await expect.poll(() => sessions.session.acknowledge.mock.calls.length).toBe(2);
    const gap = view.getByRole("alert");
    await expect.element(gap).toBeVisible();
    expect(gap.element().textContent).toContain("Screen out of sync");
    controller.type("blocked");
    expect(sessions.session.write).not.toHaveBeenCalled();
    expect(sessions.session.close).not.toHaveBeenCalled();
    expect(controller.sessionId).toBe(1);
    expect(controller.terminal.buffer.active.getLine(0)?.translateToString(true)).not.toContain(
      "DISCARDED",
    );
    old.onExit(null, true);
    controller.retry({ focus: false });
    await vi.waitFor(() => expect(sessions.opened).toHaveLength(2));
    sessions.events.onGrid?.({ cols: 100, rows: 35 });
    sessions.resolveOpen({ ...sessions.session, id: 2 });
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    old.onScreenGap?.();
    await expect.element(gap).not.toBeInTheDocument();
    expect(controller.sessionId).toBe(2);
    expect(controller.terminal.cols).toBe(100);
    controller.type("fresh");
    await expect.poll(() => sessions.session.write.mock.calls).toEqual([["fresh"]]);
  });

  it("finishes a recorded exit whose byte count includes output a screen gap discarded", async () => {
    const record = vi.fn<(entry: RecordedCommand) => void>();
    const { sessions, controller } = setup({ beginRecord: () => record });
    const view = await mount(controller);
    const events = sessions.events;
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const first = bytesOf("A");
    const queued = bytes(ACK_THRESHOLD_BYTES);
    events.onOutput(first);
    events.onGrid?.({ cols: 110, rows: 40 });
    events.onOutput(queued);
    for (let i = 0; i < 256; i++) events.onGrid?.({ cols: i % 2 ? 80 : 120, rows: 40 });
    const discarded = bytesOf("DISCARDED");
    events.onOutput(discarded);
    await expect.element(view.getByRole("alert")).toBeVisible();
    // The host counts every byte it sent, including those the gap dropped.
    events.onExit(0, false, first.length + queued.length + discarded.length);
    await vi.waitFor(() => expect(controller.status).toMatchObject({ kind: "exited", code: 0 }));
  });

  it("can resume new output on the original session when the host cannot restore a lost screen", async () => {
    const { sessions, controller } = setup();
    const view = await mount(controller);
    const recoverScreen = vi.fn<() => Promise<void>>(async () => {
      throw new SessionCommandError({ code: "unavailable", message: "checkpoint unavailable" });
    });
    sessions.resolveOpen({ ...sessions.session, recoverScreen });
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    sessions.events.onScreenGap?.();
    const resume = view.getByRole("button", { name: "Resume with a blank screen" });
    await expect.element(resume).toBeVisible();
    controller.type("blocked");
    expect(sessions.session.write).not.toHaveBeenCalled();
    sessions.events.onGrid?.({ cols: 100, rows: 28 });
    await resume.click();
    sessions.events.onOutput(new TextEncoder().encode("NEW"));
    await vi.waitFor(() =>
      expect(controller.terminal.buffer.active.getLine(0)?.translateToString(true)).toBe("NEW"),
    );
    expect([controller.terminal.cols, controller.terminal.rows]).toEqual([100, 28]);
    controller.type("ok");
    await expect.poll(() => sessions.session.write.mock.calls).toEqual([["ok"]]);
    expect(recoverScreen).toHaveBeenCalledOnce();
  });

  it("restores the same live alternate screen after a gap and follows adjacent committed resizes", async () => {
    const { sessions, controller } = setup();
    const view = await mount(controller);
    const events = sessions.events;
    const wide = { cols: 120, rows: 40 };
    const recoverScreen = vi.fn<() => Promise<void>>(async () => {});
    events.onGrid?.(wide);
    sessions.resolveOpen({ ...sessions.session, recoverScreen });
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const encoder = new TextEncoder();
    events.onOutput(encoder.encode("partial old render"));
    events.onScreenGap?.();
    expect(recoverScreen).toHaveBeenCalledOnce();
    controller.type("blocked");
    // The host paints the primary buffer before restoring its alternate screen.
    events.onScreenSnapshot?.(wide, "\x1b[HPRIMARY\x1b[?1049h\x1b[1;1HOLD-ALT\x1b[3;110H", []);
    events.onGrid?.({ cols: 80, rows: 40 });
    events.onGrid?.(wide);
    events.onOutput(encoder.encode("X"));
    const cell = (row: number, col: number) =>
      controller.terminal.buffer.active
        .getLine(row - 1)
        ?.getCell(col - 1)
        ?.getChars();
    await expect.poll(() => cell(3, 80)).toBe("X");
    expect(cell(3, 110)).toBe("");
    expect(controller.terminal.buffer.active.getLine(0)?.translateToString(true)).toBe("OLD-ALT");
    expect(controller.terminal.buffer.active.type).toBe("alternate");
    expect(controller.terminal.cols).toBe(120);
    events.onOutput(encoder.encode("\x1b[?1049l"));
    await expect
      .poll(() => controller.terminal.buffer.active.getLine(0)?.translateToString(true))
      .toBe("PRIMARY");
    expect(controller.sessionId).toBe(1);
    expect(sessions.opened).toHaveLength(1);
    expect(sessions.session.close).not.toHaveBeenCalled();
    await expect.element(view.getByText(/Screen out of sync/)).not.toBeInTheDocument();
    controller.type("restored");
    await expect.poll(() => sessions.session.write.mock.calls).toEqual([["restored"]]);
  });

  it.each([
    { prefix: [0xe5, 0x80], frames: [[0x8d, 0x5a]], glyph: "倍" },
    { prefix: [0xf0, 0xa0], frames: [[0x80], [0x80, 0x5a]], glyph: "𠀀" },
  ])(
    "renders a split checkpoint scalar $glyph before the following byte",
    async ({ prefix, frames, glyph }) => {
      const { sessions, controller } = setup();
      await mount(controller);
      const events = sessions.events;
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      events.onScreenSnapshot?.({ cols: 24, rows: 3 }, "P", prefix);
      for (const frame of frames) events.onOutput(Uint8Array.from(frame));
      const line = () => controller.terminal.buffer.active.getLine(0)?.translateToString(true);
      await expect.poll(line).toBe("P" + glyph + "Z");
      expect(controller.terminal.buffer.active.cursorX).toBe(4);
      events.onOutput(Uint8Array.of(0x21));
      await expect.poll(line).toBe("P" + glyph + "Z!");
      expect(controller.terminal.buffer.active.cursorX).toBe(5);
    },
  );

  it("discards a checkpoint scalar when a replacement screen or session starts", async () => {
    const { sessions, controller } = setup({ spec: { kind: "telnet", hostId: "a", label: "a" } });
    await mount(controller);
    const old = sessions.events;
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const grid = { cols: 24, rows: 3 };
    const line = () => controller.terminal.buffer.active.getLine(0)?.translateToString(true);
    old.onScreenSnapshot?.(grid, "P", [0xe5, 0x81]);
    await expect.poll(line).toBe("P");
    old.onScreenSnapshot?.(grid, "Q", []);
    old.onOutput(Uint8Array.of(0x8d, 0x5a));
    await expect.poll(line).toBe("QZ");
    expect(controller.terminal.buffer.active.cursorX).toBe(2);
    old.onScreenSnapshot?.(grid, "R", [0xe5, 0x81]);
    await expect.poll(line).toBe("R");
    old.onExit(null, true);
    controller.retry({ focus: false });
    await vi.waitFor(() => expect(sessions.opened).toHaveLength(2));
    const current = sessions.events;
    sessions.resolveOpen({ ...sessions.session, id: 2 });
    await vi.waitFor(() => expect(controller.sessionId).toBe(2));
    old.onOutput(Uint8Array.of(0x8d));
    current.onOutput(Uint8Array.of(0x8d, 0x21));
    const buffer = controller.terminal.buffer.active;
    await expect
      .poll(() => buffer.getLine(buffer.baseY + buffer.cursorY)?.translateToString(true))
      .toBe("!");
    expect(buffer.cursorX).toBe(1);
  });

  it("keeps malformed continuations and old decoder state out of the recovered screen", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const events = sessions.events;
    const grid = { cols: 24, rows: 3 };
    const line = () => controller.terminal.buffer.active.getLine(0)?.translateToString(true);
    events.onOutput(Uint8Array.of(0xe5, 0x81));
    events.onScreenSnapshot?.(grid, "S", []);
    events.onOutput(Uint8Array.of(0x8d, 0x21));
    await expect.poll(line).toBe("S!");
    events.onScreenSnapshot?.(grid, "T", [0xf0, 0xa0]);
    events.onOutput(Uint8Array.of(0x80, 0x41, 0x21));
    await expect.poll(line).toBe("TA!");
    expect(controller.terminal.buffer.active.cursorX).toBe(3);
  });

  it("restores a replacement checkpoint before its first live bytes", async () => {
    const { sessions, controller } = setup({ spec: { kind: "telnet", hostId: "a", label: "a" } });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const line = () => controller.terminal.buffer.active.getLine(0)?.translateToString(true);
    const old = sessions.events;
    old.onOutput(Uint8Array.of(0x50));
    await expect.poll(line).toBe("P");
    old.onExit(null, true);
    controller.retry({ focus: false });
    await vi.waitFor(() => expect(sessions.opened).toHaveLength(2));
    const next = sessions.events;
    sessions.resolveOpen({ ...sessions.session, id: 2 });
    await vi.waitFor(() => expect(controller.sessionId).toBe(2));
    next.onScreenSnapshot?.({ cols: 24, rows: 3 }, "S\x1b[31", []);
    next.onOutput(Uint8Array.of(0x6d, 0x21));
    await expect.poll(line).toBe("S!");
    const screen = controller.terminal.buffer.active;
    expect(screen.getLine(0)?.getCell(1)?.getFgColor()).toBe(1);
    expect(screen.cursorX).toBe(2);
  });

  it("uses the restored paste and mouse modes when input reopens", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.events.onScreenSnapshot?.({ cols: 80, rows: 24 }, inputModes.checkpoint, []);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    await expect.poll(() => controller.getScreenGap()).toBe(false);
    expect(controller.terminal.modes.mouseTrackingMode).toBe("vt200");
    expect(controller.agentPasteProblem(false)).toBeUndefined();
    controller.terminal.paste("PASTE");
    await expect
      .poll(() => sessions.session.write.mock.calls)
      .toEqual([["\x1b[200~PASTE\x1b[201~"]]);
  });

  it("accepts an initial remote checkpoint and split Unicode before open resolves", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    const recoverScreen = vi.fn<() => Promise<void>>(async () => {});
    const events = sessions.events;
    events.onScreenSnapshot?.({ cols: 120, rows: 40 }, "\x1b[?1049h\x1b[HOLD\x1b[3;80H", [0xe2]);
    events.onOutput(Uint8Array.from([0x82, 0xac]));
    sessions.resolveOpen({ ...sessions.session, recoverScreen });
    await expect
      .poll(() => controller.terminal.buffer.active.getLine(2)?.getCell(79)?.getChars())
      .toBe("\u20ac");
    expect(controller.terminal.buffer.active.getLine(0)?.translateToString(true)).toBe("OLD");
    expect(controller.getScreenGap()).toBe(false);
    expect(controller.terminal.cols).toBe(120);
    expect(sessions.opened).toHaveLength(1);
    expect(recoverScreen).not.toHaveBeenCalled();
  });

  it("holds the committed size when the shared PTY refuses the local resize", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    const { onGrid, onControl } = sessions.events;
    onGrid?.({ cols: 120, rows: 40 });
    onControl?.(false, 1, { cols: 120, rows: 40 });
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    onControl?.(true, 2, { cols: 120, rows: 40 });
    await vi.waitFor(() => expect(sessions.session.resize).toHaveBeenCalled());
    expect([controller.terminal.cols, controller.terminal.rows]).toEqual([120, 40]);
    onGrid?.({ cols: 100, rows: 35 });
    expect([controller.terminal.cols, controller.terminal.rows]).toEqual([100, 35]);
  });

  it.each([
    { gap: true, expected: [["after"]] },
    { gap: false, expected: [["before"], ["after"]] },
  ])(
    "delivers startup input only from the current screen with grant 0 (gap: $gap)",
    async ({ gap, expected }) => {
      const { sessions, controller } = setup();
      await mount(controller);
      const events = sessions.events;
      events.onControl?.(true, 0);
      controller.type("before");
      if (gap) events.onScreenGap?.();
      expect(controller.getScreenGap()).toBe(gap);
      if (gap) {
        controller.type("during");
        events.onScreenSnapshot?.({ cols: 80, rows: 24 }, "fresh", []);
      }
      await expect.poll(() => controller.getScreenGap()).toBe(false);
      controller.type("after");
      expect(sessions.session.write).not.toHaveBeenCalled();
      sessions.resolveOpen();
      await expect.poll(() => sessions.session.write.mock.calls).toEqual(expected);
    },
  );

  it("drops an in-flight startup write from an earlier grant after local control returns", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    const control = sessions.events.onControl!;
    controller.type("before");
    control(false, 1, { cols: 100, rows: 30 });
    control(true, 2, { cols: 100, rows: 30 });
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    controller.type("after");
    await expect.poll(() => sessions.session.write.mock.calls).toEqual([["after"]]);
  });

  it("ignores old control changes and replies after reopening a terminal", async () => {
    const { controller, sessions } = setup({ spec: { kind: "telnet", hostId: "a", label: "a" } });
    const view = await mount(controller);
    const old = sessions.events;
    let fail!: (error: Error) => void;
    sessions.resolveOpen({
      ...sessions.session,
      takeControl: () =>
        new Promise<void>((_, reject) => {
          fail = reject;
        }),
    });
    old.onControl?.(false, 1);
    const button = view.getByRole("button", { name: "Take control" });
    await button.click();
    old.onExit(null, true);
    controller.retry({ focus: false });
    await vi.waitFor(() => expect(sessions.opened).toHaveLength(2));
    const takeControl = vi.fn<NonNullable<TerminalSession["takeControl"]>>(async () => {});
    sessions.events.onControl?.(false, 1);
    sessions.resolveOpen({ ...sessions.session, id: 2, takeControl });
    old.onControl?.(true, 9);
    fail(new Error("old request"));
    await expect.element(button).toBeEnabled();
    expect(controller.sessionId).toBe(2);
    expect(controller.inputLocked).toBe(true);
    await button.click();
    expect(takeControl.mock.calls).toEqual([[1]]);
  });

  const recordingSessions = [
    { kind: "local", project: "work" },
    sshTo("box"),
    { kind: "telnet", hostId: "box", label: "box" },
  ] satisfies SessionSpec[];

  it.each(
    recordingSessions.flatMap((spec) => [
      { spec, newline: true },
      { spec, newline: false },
    ]),
  )(
    "keeps the last $spec.kind command when exit overtakes its output (newline $newline)",
    async ({ spec, newline }) => {
      // The history keeps the command's full output when its mark claims it.
      const kept = { id: "c".repeat(32), bytes: 5, cut: false, kept: true };
      const record = vi.fn<(entry: RecordedCommand) => Promise<typeof kept> | undefined>((entry) =>
        entry.mark ? Promise.resolve(kept) : undefined,
      );
      const { sessions, controller } = setup({ spec, beginRecord: () => record });
      await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));

      const prompt = bytesOf("\x1b]133;A\x07$ \x1b]133;B\x07");
      sessions.events.onOutput(prompt);
      await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
      controller.type("make\r");
      const start = bytesOf("make\r\n\x1b]133;C\x07first\r\n");
      sessions.events.onOutput(start);
      await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
      // Leave a written space at the wrap and finish on a wide glyph.
      const line = "last".padEnd(controller.terminal.cols - 1, ".") + " 行";
      const last = bytesOf(line + (newline ? "\r\n" : "") + "\x1b]133;D;3\x07");
      sessions.events.onExit(3, false, prompt.length + start.length + last.length);
      expect(record).not.toHaveBeenCalled();
      expect(controller.inputLocked).toBe(true);
      sessions.events.onOutput(last.subarray(0, last.length - 1));
      await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
      expect(record).not.toHaveBeenCalled();
      sessions.events.onOutput(last.subarray(-1));
      expect(record).not.toHaveBeenCalled();
      await vi.waitFor(() =>
        expect(record).toHaveBeenCalledExactlyOnceWith(
          expect.objectContaining({
            command: "make",
            output: "first\n" + line,
            exit: 3,
            // Claimed once, by its number and the status its end carried.
            mark: { ordinal: 1, exit: 3 },
          }),
        ),
      );
      await vi.waitFor(() => expect(controller.outputTarget?.fullOutput).toEqual(kept));
      expect(record).toHaveBeenCalledOnce();
    },
  );

  it("cuts an echoed answer at exit and excludes a prompt printed after D", async () => {
    const record = vi.fn<(entry: RecordedCommand) => void>();
    const { sessions, controller } = setup({ beginRecord: () => record });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const prompt = bytesOf("\x1b]133;A\x07$ \x1b]133;B\x07");
    sessions.events.onOutput(prompt);
    await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    controller.type("login\r");
    const request = bytesOf("login\r\n\x1b]133;C\x07Password: ");
    sessions.events.onOutput(request);
    await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    controller.type("synthetic-answer\r");
    const result = bytesOf("synthetic-answer\r\ndenied\x1b]133;D;1\x07next prompt$ ");
    sessions.events.onOutput(result);
    await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    expect(record).not.toHaveBeenCalled();
    sessions.events.onExit(1, false, prompt.length + request.length + result.length);
    expect(record).toHaveBeenCalledExactlyOnceWith(
      expect.objectContaining({ command: "login", output: "Password: •••\ndenied", exit: 1 }),
    );
  });

  it.each(
    recordingSessions.flatMap((spec) => [
      { spec, interrupt: true, newline: false, exit: true },
      { spec, interrupt: true, newline: true, exit: false },
      { spec, interrupt: false, newline: true, exit: false },
    ]),
  )(
    "protects a pending $spec.kind answer at D (interrupt $interrupt, newline $newline, exit $exit)",
    async ({ spec, interrupt, newline, exit }) => {
      const record = vi.fn<(entry: RecordedCommand) => void>();
      const { sessions, controller } = setup({ spec, beginRecord: () => record });
      await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      const prompt = "\x1b]133;A\x07$ \x1b]133;B\x07";
      let total = 0;
      const show = async (text: string) => {
        const data = bytesOf(text);
        total += data.length;
        sessions.events.onOutput(data);
        await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
      };
      await show(prompt);
      controller.type("login\r");
      await show("login\r\n\x1b]133;C\x07ready\r\nAPI key: ");
      controller.type("synthetic-answer");
      await show("synthetic-answer");
      if (interrupt) controller.type("\x03");
      await show((interrupt ? "^C" : "") + (newline ? "\r\n" : "") + "\x1b]133;D;130\x07");
      expect(record).not.toHaveBeenCalled();
      if (exit) sessions.events.onExit(130, false, total);
      else await show("later output\r\n" + prompt);
      expect(record).toHaveBeenCalledExactlyOnceWith(
        expect.objectContaining({
          command: "login",
          output: interrupt ? "ready\nAPI key: •••" : "ready",
          exit: 130,
        }),
      );
      if (exit) return;
      controller.type("pwd\r");
      await show("pwd\r\n\x1b]133;C\x07/work\x1b]133;D;0\x07" + prompt);
      expect(record).toHaveBeenCalledTimes(2);
      expect(record).toHaveBeenLastCalledWith(
        expect.objectContaining({ command: "pwd", output: "/work", exit: 0 }),
      );
    },
  );

  it.each([true, false])("drains before Telnet retry (new shell marked %s)", async (hasMarks) => {
    const entries: RecordedCommand[] = [];
    const { sessions, controller } = setup({
      spec: { kind: "telnet", hostId: "box", label: "box" },
      beginRecord: () => (entry) => {
        entries.push(entry);
      },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const prompt = bytesOf("\x1b]133;A\x07$ \x1b]133;B\x07");
    const start = bytesOf("build\r\n\x1b]133;C\x07");
    const last = bytesOf("old result\x1b]133;D;4\x07");
    const old = sessions.events;
    old.onOutput(prompt);
    await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    controller.type("build\r");
    old.onOutput(start);
    old.onExit(null, true, prompt.length + start.length + last.length);
    controller.retry();
    expect(sessions.opened).toHaveLength(1);
    old.onOutput(last);
    await vi.waitFor(() => expect(controller.status.kind).toBe("failed"));
    expect(entries).toMatchObject([{ command: "build", output: "old result", exit: 4 }]);
    controller.retry();
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    old.onOutput(bytesOf("stale data"));
    const next = sessions.events;
    const nextPrompt = hasMarks ? prompt : bytesOf("$ ");
    next.onOutput(nextPrompt);
    await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    controller.type("date\r");
    const result = bytesOf(
      hasMarks ? "date\r\n\x1b]133;C\x07new result\x1b]133;D;0\x07" : "date\r\nnew result\r\n",
    );
    next.onOutput(result);
    await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    expect(entries).toHaveLength(1);
    next.onExit(0, false, nextPrompt.length + result.length);
    await vi.waitFor(() =>
      expect(entries).toMatchObject([
        { command: "build", output: "old result", exit: 4 },
        { command: "date", output: "new result", exit: hasMarks ? 0 : null },
      ]),
    );
  });

  it("preserves queued raw keystrokes when Chat is requested during a write", async () => {
    const { controller, sessions } = setup();
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const first = deferred();
    sessions.session.write.mockImplementationOnce(() => first.promise);
    controller.type("draft");
    controller.type(" suffix");
    try {
      await expect(controller.setChatInputLocked(true)).rejects.toThrow(/raw input/i);
      expect(controller.inputLocked).toBe(false);
    } finally {
      first.resolve();
    }
    await vi.waitFor(() =>
      expect(sessions.session.write.mock.calls).toEqual([["draft"], [" suffix"]]),
    );
    await controller.setChatInputLocked(true);
    expect(controller.inputLocked).toBe(true);
  });

  it("drops pending raw input and old terminal callbacks across chat handoff", async () => {
    const key = { hostId: null, instance: "plain", runtimeId: "old" };
    const conversation = { hostId: null, cli: "claude-code", id: "local-conversation" };
    const { sessions, controller } = setup({
      spec: {
        kind: "plain-agent",
        hostId: null,
        hostLabel: "This computer",
        label: "Claude Code",
        key,
        conversation,
      },
    });
    await mount(controller);
    const old = sessions.events;
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    await controller.setChatInputLocked(true);
    controller.type("old input");
    old.onExit(0, false);
    expect(controller.lostConversation).toBeUndefined();
    expect(controller.keepsProcessOnSwitch).toBe(true);
    const receiver = { key, generation: "handoff" };
    const resumed = controller.resumeFromChat(receiver);
    const current = sessions.events;
    expect(current).not.toBe(old);
    expect(sessions.opened.at(-1)?.spec).toMatchObject({ fromChat: receiver });
    // An old exit callback can arrive after the replacement has already opened.
    current.onOutput(new TextEncoder().encode("fresh prompt"));
    const replacement = {
      ...new FakeSessions().session,
      id: 2,
      agentKey: { ...key, runtimeId: "new" },
      conversation,
    };
    sessions.resolveOpen(replacement);
    await resumed;
    old.onExit(0, false);
    old.onOutput(new TextEncoder().encode("stale output"));
    expect(controller.status.kind).toBe("running");
    expect(controller.spec).not.toHaveProperty("fromChat");
    expect(controller.spec).not.toHaveProperty("exited");
    await controller.setChatInputLocked(false);
    controller.type("new input");
    await vi.waitFor(() => expect(replacement.write.mock.calls).toEqual([["new input"]]));
    // The queue merges what is typed while a write is in flight. Let Enter
    // go out alone first.
    controller.type("\r");
    await vi.waitFor(() => expect(replacement.write.mock.calls).toEqual([["new input"], ["\r"]]));
    controller.type("next input\r");
    await vi.waitFor(() =>
      expect(replacement.write.mock.calls).toEqual([["new input"], ["\r"], ["next input\r"]]),
    );
    expect(sessions.session.write).not.toHaveBeenCalled();
    await vi.waitFor(() =>
      expect(controller.terminal.buffer.active.getLine(0)?.translateToString(true)).toBe(
        "fresh prompt",
      ),
    );
  });

  it("waits for a synthetic runtime attachment's focus before completing a fromChat open", async () => {
    const key = { hostId: null, instance: "plain", runtimeId: "old" };
    const conversation = { hostId: null, cli: "claude-code", id: "local-conversation" };
    const takeRequest = vi.fn<() => AgentStartView | undefined>();
    const spec: SessionSpec = {
      kind: "plain-agent",
      hostId: null,
      hostLabel: "This computer",
      label: "Claude Code",
      key,
      conversation,
      takeRequest,
    };
    const focus = deferred();
    let restoringFocus: Promise<void> | undefined;
    const { sessions, controller } = setup({
      spec,
      runtime: {
        attached: () => {
          restoringFocus = focus.promise;
        },
        get restoringFocus() {
          return restoringFocus;
        },
        created: vi.fn<() => void>(),
        topology: vi.fn<() => void>(),
      },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    takeRequest.mockClear();
    await controller.setChatInputLocked(true);
    const receiver = { key, generation: "handoff" };
    const replacement = {
      ...new FakeSessions().session,
      id: 2,
      agentKey: { ...key, runtimeId: "new" },
      conversation,
    };
    const ready = vi.fn<() => void>();
    const resumed = controller.resumeFromChat(receiver).then(ready);
    // Plain agents don't emit runtime attachments. Combine the two callbacks
    // here to check ordering in the controller's shared open path (#748, #919).
    sessions.events.runtime!.attached({
      key: replacement.agentKey,
      witness: 1,
      path: "pty",
      firstScreenMark: true,
    });
    sessions.resolveOpen(replacement);
    try {
      sessions.events.onOutput(new TextEncoder().encode("Raw prompt"));
      await vi.waitFor(() => expect(controller.screenSnapshot()).toContain("Raw prompt"));
      expect(ready).not.toHaveBeenCalled();
      expect(controller.status.kind).toBe("starting");
      expect(controller.sessionId).toBeUndefined();
      expect(controller.spec).toMatchObject({ key, conversation });
      expect(controller.inputLocked).toBe(true);
      controller.type("early\r");
      controller.type("also early\r");
      expect(sessions.session.write).not.toHaveBeenCalled();
      expect(replacement.write).not.toHaveBeenCalled();
    } finally {
      focus.resolve();
    }
    await resumed;
    expect(controller.status.kind).toBe("running");
    expect(controller.sessionId).toBe(replacement.id);
    expect(controller.spec).toMatchObject({ key: replacement.agentKey, conversation });
    expect(controller.spec).not.toHaveProperty("fromChat");
    expect(controller.inputLocked).toBe(true);
    controller.type("still locked\r");
    await controller.setChatInputLocked(false);
    expect(replacement.write).not.toHaveBeenCalled();
    expect(controller.inputLocked).toBe(false);
    controller.type("first\r");
    await vi.waitFor(() => expect(replacement.write.mock.calls).toEqual([["first\r"]]));
    controller.type("next\r");
    await vi.waitFor(() => expect(replacement.write.mock.calls).toEqual([["first\r"], ["next\r"]]));
    expect(sessions.session.write).not.toHaveBeenCalled();
    expect(sessions.opened.map((open) => open.spec)).toEqual([
      spec,
      { ...spec, fromChat: receiver },
    ]);
    expect(takeRequest).not.toHaveBeenCalled();
  });

  it("keeps raw recovery available when the resumed CLI exits before open acknowledges", async () => {
    const key = { hostId: null, instance: "plain", runtimeId: "original" };
    const conversation = { hostId: null, cli: "claude-code", id: "saved-conversation" };
    const { controller, sessions } = setup({
      spec: {
        kind: "plain-agent",
        key,
        conversation,
        hostId: null,
        hostLabel: "This computer",
        label: "Claude Code",
      },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    await controller.setChatInputLocked(true);
    sessions.events.onExit(0, false);
    const opening = controller.resumeFromChat({ key, generation: "handoff" });
    sessions.events.onExit(1, false);
    Object.assign(sessions.session, {
      agentKey: { ...key, runtimeId: "replacement" },
      conversation,
    });
    sessions.resolveOpen();
    await opening;
    await controller.setChatInputLocked(false);
    expect(controller.status).toMatchObject({ kind: "exited", code: 1 });
    expect(controller.lostConversation).toEqual(conversation);
  });

  it("keeps the manually typed line when an automatic Enter is refused", async () => {
    const { controller } = await running("web");
    controller.type("manual");
    const finish = vi.fn<(sent: boolean) => void>();
    controller.withAutomaticInput({ write: async () => false, finish }, () =>
      controller.type("\r"),
    );
    await expect.poll(() => finish.mock.calls).toEqual([[false]]);
    expect(controller.canSendFromTrigger).toBe(false);
  });

  it("settles unused automatic admissions and drops automatic input behind a cancelled paste", async () => {
    const { controller, sessions } = await running("web");
    const write = vi.fn<(session: TerminalSession, data: string) => Promise<boolean>>(
      async () => true,
    );
    const unused = vi.fn<(sent: boolean) => void>();
    controller.withAutomaticInput({ write, finish: unused }, () => {});
    expect(unused.mock.calls).toEqual([[false]]);

    const paste = vi.fn<(sent: boolean) => void>();
    const following = vi.fn<(sent: boolean) => void>();
    controller.withAutomaticInput({ write, finish: paste }, () =>
      controller.type("one\rtwo\r", { paste: true }),
    );
    expect(controller.getPasteRequest()).toBeDefined();
    controller.withAutomaticInput({ write, finish: following }, () => controller.type("three"));
    controller.answerPaste(false);
    expect(paste.mock.calls).toEqual([[false]]);
    expect(following.mock.calls).toEqual([[false]]);
    expect(write).not.toHaveBeenCalled();
    expect(sessions.session.write).not.toHaveBeenCalled();
  });

  it("holds its first open until the pane it replaces has closed its session", async () => {
    const { sessions, controller } = setup({
      spec: {
        kind: "runtime",
        hostId: "web",
        label: "web",
        key: { instance: "tmux:1:2", runtimeId: "$0" },
        witness: 1,
      },
    });
    const late = deferred();
    controller.holdOpenUntil(late.promise);
    await mount(controller);
    // The old session's permit is not back yet: nothing is opened.
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(sessions.opened).toHaveLength(0);
    late.resolve();
    await vi.waitFor(() => expect(sessions.opened).toHaveLength(1));
  });

  it.each([
    ["the client ended: the app attaches the key, nothing opens again", true, 1],
    ["the client is alive: the pane opens again as it was", false, 2],
  ])("Try again on a window's pane, where %s", async (_name, ended, opens) => {
    const retryByKey = vi.fn<() => boolean>(() => ended);
    const { sessions, controller } = setup({
      spec: {
        kind: "runtime",
        hostId: "web",
        label: "web",
        key: { instance: "tmux:1:2", runtimeId: "$0" },
        witness: 1,
        control: 7,
        window: 0,
        pane: 1,
      },
      retryByKey,
    });
    await mount(controller);
    sessions.rejectOpen(offline());
    await vi.waitFor(() => expect(controller.status.kind).toBe("failed"));
    controller.retry();
    await new Promise((resolve) => setTimeout(resolve, 30));
    expect(retryByKey).toHaveBeenCalledOnce();
    expect(sessions.opened).toHaveLength(opens);
  });

  it.each([
    ["a switch chain A to B to C", 2],
    ["a switch chain A to B to C to D", 3],
    ["a switch chain of eight", 7],
  ])("keeps the oldest outstanding close in a replacement chain: %s", async (_name, switches) => {
    // A backend with room for exactly one session whose close takes a moment:
    // an open that comes before the oldest permit is back is refused.
    let live = 0;
    const refused: string[] = [];
    const backend: SessionClient = {
      async open(spec) {
        if (live >= 1) {
          refused.push(spec.kind);
          throw new SessionCommandError({ code: "limit_reached", message: "full" });
        }
        live += 1;
        return {
          ...new FakeSessions().session,
          async close() {
            await new Promise((resolve) => setTimeout(resolve, 80));
            live -= 1;
          },
        };
      },
    };
    const make = () => {
      const controller = new TerminalController(backend, { spec: sshTo("a") });
      controllers.push(controller);
      return controller;
    };
    let current = make();
    await mount(current);
    await vi.waitFor(() => expect(current.status.kind).toBe("running"));
    // Each switch replaces the pane before the previous one has opened.
    for (let n = 0; n < switches; n += 1) {
      const old = current;
      old.dispose();
      current = make();
      current.holdOpenUntil(old.closed);
      // oxlint-disable-next-line no-await-in-loop -- one pane at a time, as a person clicks
      await mount(current);
    }
    await vi.waitFor(() => expect(current.status.kind).toBe("running"), { timeout: 5000 });
    expect(refused).toEqual([]);
    expect(live).toBe(1);
  });

  it("keeps a host suggestion out of the terminal and accepts only its next word", async () => {
    let unlocked = true;
    let changed: (() => void) | undefined;
    const { sessions, controller } = setup({
      suggestions: {
        current: () => (unlocked ? "host" : undefined),
        read: async () => ({ history: ["git status --short"], snippets: [] }),
        subscribe: (fn) => {
          changed = fn;
          return () => {};
        },
      },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    sessions.events.onOutput(new TextEncoder().encode("\x1b]133;A\x07$ \x1b]133;B\x07git"));
    await vi.waitFor(() =>
      expect(document.querySelector(".terminal-history-suggestion")?.textContent).toBe(
        " status --short",
      ),
    );
    const buffer = controller.terminal.buffer.active;
    expect(buffer.getLine(buffer.cursorY)?.translateToString(true)).toBe("$ git");
    expect(controller.screenSnapshot()).not.toContain("status --short");
    controller.focus();
    await userEvent.keyboard("{Control>}{ArrowRight}{/Control}");
    await vi.waitFor(() =>
      expect(sessions.session.write.mock.calls.map(([text]) => text)).toContain(" status"),
    );
    sessions.events.onOutput(new TextEncoder().encode(" status"));
    await vi.waitFor(() =>
      expect(document.querySelector(".terminal-history-suggestion")?.textContent).toBe(" --short"),
    );
    unlocked = false;
    changed?.();
    await vi.waitFor(() =>
      expect(document.querySelector(".terminal-history-suggestion")).toBeNull(),
    );
    expect(sessions.session.write.mock.calls.map(([text]) => text)).not.toContain("\r");
  });
  it("keeps a held accept valid through cursor-only output and drops it when the line changes", async () => {
    const { sessions, controller } = setup({
      suggestions: {
        current: () => "a",
        read: async () => ({ history: ["git status --short"], snippets: [] }),
        subscribe: () => () => {},
      },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    sessions.events.onOutput(new TextEncoder().encode("\x1b]133;A\x07$ \x1b]133;B\x07git"));
    await vi.waitFor(() =>
      expect(document.querySelector(".terminal-history-suggestion")?.textContent).toBe(
        " status --short",
      ),
    );
    const held = deferred();
    let valid: (() => boolean) | undefined;
    controller.setInputListener(undefined, (_data, check) => {
      valid = check;
      return held.promise.then(() => false);
    });
    controller.focus();
    await userEvent.keyboard("{ArrowRight}");
    await vi.waitFor(() => expect(valid).toBeDefined());
    // Hides the cursor; the paste mode after it marks the chunk as parsed.
    sessions.events.onOutput(new TextEncoder().encode("\x1b[?25l\x1b[?2004h"));
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
    expect(valid?.()).toBe(true);
    sessions.events.onOutput(new TextEncoder().encode("x"));
    await vi.waitFor(() => expect(valid?.()).toBe(false));
    held.resolve();
  });
  it.each([
    ["{ArrowRight}", " status --short"],
    ["{End}", " status --short"],
    ["{Tab}", "\t"],
    ["{ArrowUp}", "\x1b[A"],
    ["{ArrowDown}", "\x1b[B"],
    ["{Control>}r{/Control}", "\x12"],
  ])("handles %s at a ghost without taking the shell's other keys", async (keys, expected) => {
    const { sessions, controller } = setup({
      suggestions: {
        current: () => "a",
        read: async () => ({ history: ["git status --short"], snippets: [] }),
        subscribe: () => () => {},
      },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    sessions.events.onOutput(new TextEncoder().encode("\x1b]133;A\x07$ \x1b]133;B\x07git"));
    await vi.waitFor(() =>
      expect(document.querySelector(".terminal-history-suggestion")?.textContent).toBe(
        " status --short",
      ),
    );
    controller.focus();
    await userEvent.keyboard(keys);
    await vi.waitFor(() =>
      expect(sessions.session.write.mock.calls.map(([text]) => text)).toEqual([expected]),
    );
  });
  it("drops the ghost when the cursor moves before a literal space or the alternate screen opens", async () => {
    const { sessions, controller } = setup({
      suggestions: {
        current: () => "a",
        read: async () => ({ history: ["git status"], snippets: [] }),
        subscribe: () => () => {},
      },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const echo = (text: string) => sessions.events.onOutput(new TextEncoder().encode(text));
    const suffix = () =>
      controller.terminal.element?.querySelector(".terminal-history-suggestion")?.textContent;
    echo("\x1b]133;A\x07$ \x1b]133;B\x07git ");
    await vi.waitFor(() => expect(suffix()).toBe("status"));
    echo("\x1b[D");
    await vi.waitFor(() => expect(suffix()).toBeUndefined());
    echo("\x1b[C");
    await vi.waitFor(() => expect(suffix()).toBe("status"));
    echo("\x1b[?1049h");
    await vi.waitFor(() => expect(suffix()).toBeUndefined());
  });

  it.each([
    ["other", "ctrl+arrowright", "{Control>}{ArrowRight}{/Control}", "\x1b[1;5C"],
    ["mac", "alt+arrowright", "{Alt>}{ArrowRight}{/Alt}", "\x1b[1;3C"],
  ] as const)(
    "keeps the %s word chord in the terminal with a saved app override",
    async (platform, chord, keys, shellKey) => {
      const { keymap, problems } = loadKeymap(
        JSON.stringify({ [platform]: { "vault.open": [chord] } }),
        platform,
      );
      expect(problems).toContainEqual({
        action: "vault.open",
        binding: chord,
        reason: "passed to the terminal",
      });
      const { sessions, controller } = setup({
        mac: platform === "mac",
        suggestions: {
          current: () => "db",
          read: async () => ({ history: ["git status --short"], snippets: [] }),
          subscribe: () => () => {},
        },
      });
      controller.setKeyHandler((event) => keymap.match(event) !== undefined);
      await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      controller.focus();
      await userEvent.keyboard(keys);
      await vi.waitFor(() => expect(sessions.session.write.mock.calls.flat()).toEqual([shellKey]));
      sessions.events.onOutput(new TextEncoder().encode("\x1b]133;A\x07$ \x1b]133;B\x07git"));
      await vi.waitFor(() =>
        expect(document.querySelector(".terminal-history-suggestion")?.textContent).toBe(
          " status --short",
        ),
      );
      await userEvent.keyboard(keys);
      await vi.waitFor(() =>
        expect(sessions.session.write.mock.calls.flat()).toEqual([shellKey, " status"]),
      );
    },
  );

  it.each(["prefix", "prompt"])(
    "rejects an already visible suffix after its %s changes",
    async (change) => {
      const read = vi
        .fn<() => Promise<{ history: string[]; snippets: string[] }>>()
        .mockResolvedValueOnce({ history: ["git status"], snippets: [] })
        .mockResolvedValue({ history: [], snippets: [] });
      const { sessions, controller } = setup({
        suggestions: { current: () => "host", read, subscribe: () => () => {} },
      });
      await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      const prompt = "\x1b]133;A\x07$ \x1b]133;B\x07git";
      const write = (text: string) =>
        new Promise<void>((resolve) => controller.terminal.write(text, resolve));
      await write(prompt);
      await vi.waitFor(() =>
        expect(document.querySelector(".terminal-history-suggestion")?.textContent).toBe(" status"),
      );
      await write(change === "prefix" ? "x" : "\r\n" + prompt);
      controller.focus();
      await userEvent.keyboard("{End}");
      await vi.waitFor(() => expect(sessions.session.write.mock.calls.flat()).toContain("\x1b[F"));
      expect(sessions.session.write.mock.calls.flat()).not.toContain(" status");
    },
  );

  it("repositions an eligible visible suffix after the terminal grid changes", async () => {
    const { sessions, controller } = setup({
      suggestions: {
        current: () => "db",
        read: async () => ({ history: ["git status"], snippets: [] }),
        subscribe: () => () => {},
      },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const registered = vi.spyOn(controller.terminal, "registerDecoration");
    sessions.events.onOutput(new TextEncoder().encode("\x1b]133;A\x07$ \x1b]133;B\x07git"));
    const ghost = () =>
      controller.terminal.element?.querySelector(".terminal-history-suggestion")?.textContent;
    await vi.waitFor(() => expect(ghost()).toBe(" status"));
    const previous = registered.mock.results.at(-1)!.value!;
    controller.terminal.resize(controller.terminal.cols + 1, controller.terminal.rows);
    expect(previous.isDisposed).toBe(true);
    await vi.waitFor(() => expect(registered.mock.results.at(-1)?.value?.isDisposed).toBe(false));
    await vi.waitFor(() => expect(ghost()).toBe(" status"));
  });

  it("ignores delayed history after a new prompt even when the same prefix is echoed", async () => {
    let finish!: (data: { history: string[]; snippets: string[] }) => void;
    const read = vi
      .fn<() => Promise<{ history: string[]; snippets: string[] }>>()
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            finish = resolve;
          }),
      )
      .mockResolvedValue({ history: [], snippets: [] });
    const { sessions, controller } = setup({
      suggestions: { current: () => "a", read, subscribe: () => () => {} },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const echo = (s: string) => sessions.events.onOutput(new TextEncoder().encode(s));
    const prompt = "\x1b]133;A\x07$ \x1b]133;B\x07git";
    echo(prompt);
    await vi.waitFor(() => expect(read).toHaveBeenCalledOnce());
    echo("\r\n" + prompt);
    await vi.waitFor(() => expect(read).toHaveBeenCalledTimes(2));
    finish({ history: ["git secret"], snippets: [] });
    await new Promise((resolve) => setTimeout(resolve, 5));
    expect(document.querySelector(".terminal-history-suggestion")).toBeNull();
    controller.focus();
    await userEvent.keyboard("{End}");
    expect(sessions.session.write.mock.calls.map(([text]) => text)).not.toContain(" secret");
  });

  it("opens one session sized to the terminal grid on first attach", async () => {
    const { sessions, controller } = setup();
    expect(sessions.opened).toHaveLength(0);
    await mount(controller);
    expect(sessions.opened).toHaveLength(1);
    const { size } = sessions.opened[0]!;
    expect(size.cols).toBeGreaterThan(10);
    expect(size.rows).toBeGreaterThan(3);
  });

  it("takes its colors, ANSI palette included, from the theme tokens", async () => {
    const { controller } = setup();
    await mount(controller);
    const read = () => controller.terminal.options.theme ?? {};
    document.documentElement.classList.add("dark");
    try {
      controller.refreshTheme();
      expect(read().background).toBe(css("--terminal-background"));
      expect(read().red).toBe(css("--terminal-red"));
      expect(read().brightMagenta).toBe(css("--terminal-bright-magenta"));
      const dark = read().red;
      document.documentElement.classList.replace("dark", "light");
      controller.refreshTheme();
      expect(read().red).toBe(css("--terminal-red"));
      expect(read().red).not.toBe(dark);
    } finally {
      document.documentElement.classList.remove("dark", "light");
    }
  });

  it("keeps the session and screen when the view remounts elsewhere", async () => {
    const { sessions, controller } = setup();
    const first = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    controller.terminal.write("kept-on-screen");
    await first.unmount();

    const second = await mount(controller);
    expect(sessions.opened).toHaveLength(1);
    expect(sessions.session.close).not.toHaveBeenCalled();
    expect(second.container.contains(controller.terminal.element!)).toBe(true);
    const line = controller.terminal.buffer.active.getLine(0)?.translateToString(true);
    expect(line).toBe("kept-on-screen");
  });

  it("tells the session the new size when the view remounts into a smaller host", async () => {
    // Inline sizes: these tests run without the app's CSS.
    const sized = (width: number) => (
      <div style={{ width, height: 300 }}>
        <TerminalView controller={controller} />
      </div>
    );
    const { sessions, controller } = setup();
    const first = await render(sized(600));
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const before = sessions.opened[0]!.size;
    await first.unmount();
    // A split halves the pane: the view remounts at half the width.
    await render(sized(300));
    await expect
      .poll(() => sessions.session.resize.mock.calls.at(-1)?.[0].cols ?? before.cols)
      .toBeLessThan(before.cols);
    // The same size again is not sent twice.
    const calls = sessions.session.resize.mock.calls.length;
    controller.attach(controller.terminal.element!.parentElement!);
    expect(sessions.session.resize.mock.calls.length).toBe(calls);
  });

  it("does not start a new session when the view remounts after the session ended", async () => {
    const { sessions, controller } = setup();
    const first = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    sessions.events.onExit(3);
    await first.unmount();
    // Closing a neighbouring pane remounts this one.
    await mount(controller);
    expect(sessions.opened).toHaveLength(1);
    expect(controller.status).toEqual({ kind: "exited", code: 3 });
  });

  it("sends typed input to the session in order", async () => {
    const { sessions, controller } = setup();
    const screen = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    await screen.getByTestId("terminal-host").click();
    await userEvent.keyboard("ls -la");
    await expect
      .poll(() => sessions.session.write.mock.calls.map(([data]) => data).join(""))
      .toBe("ls -la");
  });

  it("sends Ctrl+C at once and tells a listener what the user typed", async () => {
    const { sessions, controller } = setup();
    const view = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const heard: string[] = [];
    controller.setInputListener((data) => heard.push(data));
    await view.getByTestId("terminal-host").click();
    await userEvent.keyboard("ab{Control>}c{/Control}");
    await expect
      .poll(() => sessions.session.write.mock.calls.map(([data]) => data).join(""))
      .toBe("ab\u0003");
    expect(heard.join("")).toBe("ab\u0003");
  });

  it("brackets a shared paste only when its own shell asked for it", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const written = () => sessions.session.write.mock.calls.map(([data]) => data).join("");
    controller.typeShared("\u001b[200~a\u001b[201~");
    await expect.poll(written).toBe("a");
    controller.terminal.write("\u001b[?2004h");
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
    controller.typeShared("\u001b[200~b\u001b[201~");
    await expect.poll(written).toBe("a\u001b[200~b\u001b[201~");
  });

  it("notes what happens while off screen, most urgent first, until shown", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const write = (text: string) =>
      new Promise<void>((resolve) => {
        controller.terminal.write(text, resolve);
      });
    sessions.events.onOutput(new TextEncoder().encode("shown\r\n"));
    expect(controller.getActivity()).toBe("idle");

    controller.setWatched(false);
    sessions.events.onOutput(new TextEncoder().encode("more\r\n"));
    expect(controller.getActivity()).toBe("unread");
    await write("\u001b]133;A\u0007$ ");
    expect(controller.getActivity()).toBe("waiting");
    sessions.events.onOutput(new TextEncoder().encode("again\r\n"));
    expect(controller.getActivity()).toBe("waiting");
    await write("\u001b]133;D;2\u0007");
    expect(controller.getActivity()).toBe("error");

    controller.setWatched(true);
    expect(controller.getActivity()).toBe("idle");
    controller.setWatched(false);
    await write("\u0007");
    expect(controller.getActivity()).toBe("waiting");
  });

  it.each([
    ["A", "waiting"],
    ["A;cl=m", "waiting"],
    ["B", "unread"],
    ["D", "unread"],
    ["D;0", "unread"],
    ["D;00", "unread"],
    ["D;130", "error"],
    ["D;-1073741819", "error"],
    ["D;1;err=x", "error"],
  ])("reads OSC 133 %s while hidden as %s", async (mark, expected) => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    controller.setWatched(false);
    sessions.events.onOutput(new TextEncoder().encode(`\u001b]133;${mark}\u0007`));
    await vi.waitFor(() => expect(controller.getActivity()).toBe(expected));
  });

  it("retires task markers on a checkpoint and diagnoses only fresh commands", async () => {
    const { sessions, controller } = setup({
      spec: { kind: "local", project: "notes" },
      taskPortChecker: () => ({
        branch: "task/db",
        identity: "checkout",
        verify: async () => false,
      }),
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const send = async (text: string) => {
      sessions.events.onOutput(new TextEncoder().encode(text));
      await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    };
    const checkpoint = async () => {
      sessions.events.onScreenSnapshot?.({ cols: 80, rows: 24 }, "fresh\r\n", []);
      await expect.poll(() => controller.getScreenGap()).toBe(false);
    };
    const start =
      "\x1b]7;file://localhost/task\x07\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07";
    const failure = "Error in 2nd command line argument: database is locked\r\n\x1b]133;D;1\x07";
    await send(start);
    const markers = [...controller.terminal.markers];
    expect(markers.length).toBeGreaterThan(0);
    await checkpoint();
    expect(markers.every((marker) => marker.isDisposed)).toBe(true);
    await send(failure);
    expect(controller.getTaskPortConflict()).toBeUndefined();
    await send(start + failure);
    expect(controller.getTaskPortConflict()).toContain("SQLite database lock");
    await checkpoint();
    expect(controller.getTaskPortConflict()).toBeUndefined();
  });

  it("reports database and service contention from failed task output without exposing identifiers", async () => {
    const verify = vi.fn<(port: number) => Promise<boolean>>();
    const { sessions, controller } = setup({
      spec: { kind: "local", project: "notes" },
      taskPortChecker: (path: string) =>
        path === "/task" ? { branch: "task/db", identity: "checkout", verify } : undefined,
    });
    const view = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const send = async (text: string) => {
      sessions.events.onOutput(new TextEncoder().encode(text));
      await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    };
    const sendCommand = (message: string, status: number) =>
      send(
        "\x1b]7;file://localhost/task\x07\x1b]133;A\x07$ \x1b]133;B\x07run\r\n\x1b]133;C\x07" +
          message +
          "\r\n\x1b]133;D;" +
          status +
          "\x07",
      );
    const database = "Error in 2nd command line argument: database is locked";
    await sendCommand(database, 0);
    await sendCommand("Example: " + database, 1);
    expect(controller.getTaskPortConflict()).toBeUndefined();
    await sendCommand(database, 1);
    await expect
      .element(view.getByText("Output in task/db reported a SQLite database lock."))
      .toBeVisible();
    await sendCommand(
      'docker: Error response from daemon: Conflict. The container name "/private-fixture" is already in use by container "' +
        "b".repeat(64) +
        '". You have to remove (or rename) that container to be able to reuse that name.',
      1,
    );
    await expect
      .element(view.getByText("Output in task/db reported a container name already in use."))
      .toBeVisible();
    expect(controller.getTaskPortConflict()).not.toContain("private-fixture");
    await send("\x1b]7;file://localhost/another\x07\x1b]133;A\x07$ \x1b]133;B\x07");
    expect(controller.getTaskPortConflict()).toBeUndefined();
    expect(verify).not.toHaveBeenCalled();
  });

  it("verifies a failed task bind from marked output without publishing console text or repeat warnings", async () => {
    const verify = vi.fn<(port: number) => Promise<boolean>>().mockResolvedValue(true);
    const taskPortChecker = (folder: string) =>
      folder === "/task" ? { branch: "task/web", identity: "checkout-1", verify } : undefined;
    const { sessions, controller } = setup({
      spec: { kind: "local", project: "notes" },
      taskPortChecker,
    });
    const view = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const closed = "\x1b]133;D;";
    const cwd = "\x1b]7;file://localhost/task\x07";
    const prompt = (attrs = "") => cwd + "\x1b]133;A" + attrs + "\x07$ \x1b]133;B" + attrs + "\x07";
    const opened = prompt() + "start\r\n\x1b]133;C\x07";
    const diagnostic = "Error: listen EADDRINUSE: address already in use 127.0.0.1:3000";
    const send = async (chunk: string) => {
      sessions.events.onOutput(new TextEncoder().encode(chunk));
      await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    };
    await send(
      opened + "Example: " + diagnostic + " token=synthetic-private-value\r\n" + closed + "1\x07",
    );
    await send(opened + diagnostic + "\r\n" + closed + "0\x07");
    expect(verify).not.toHaveBeenCalled();
    // Logs can quote a real bind error while cat fails for a different reason.
    const aid = ";aid=395";
    await send(
      prompt(aid) +
        "cat prior-server.log missing-file\r\n\x1b]133;C" +
        aid +
        "\x07" +
        diagnostic +
        "\r\n" +
        diagnostic +
        "\r\ncat: missing-file: No such file or directory\r\n" +
        closed +
        "1" +
        aid +
        "\x07",
    );
    await vi.waitFor(() => expect(verify.mock.calls).toEqual([[3000]]));
    const notice = view.getByText(
      "Output in task/web mentioned a bind error. A local check found 127.0.0.1:3000 in use.",
      { exact: true },
    );
    await expect.element(notice).toBeVisible();
    expect(controller.getTaskPortConflict()).not.toContain("synthetic");
    await send(opened + diagnostic + "\r\n" + closed + "1\x07");
    await vi.waitFor(() => expect(verify).toHaveBeenCalledTimes(2));
    expect(notice.elements()).toHaveLength(1);
    verify.mockResolvedValueOnce(false);
    await send(opened + diagnostic + "\r\n" + closed + "1\x07");
    await expect.element(notice).not.toBeInTheDocument();
    let resolveLate!: (busy: boolean) => void;
    verify.mockImplementationOnce(
      () =>
        new Promise((resolve) => {
          resolveLate = resolve;
        }),
    );
    await send(opened + diagnostic + "\r\n" + closed + "1\x07");
    await vi.waitFor(() => expect(verify).toHaveBeenCalledTimes(4));
    await send("\x1b]7;file://localhost/other\x07\x1b]133;A\x07$ \x1b]133;B\x07");
    resolveLate(true);
    await Promise.resolve();
    expect(controller.getTaskPortConflict()).toBeUndefined();
  });

  it.each([
    [
      "a new command with an iTerm2 identifier",
      "\x1b]7;file://localhost/task\x07\x1b]133;A;aid=395\x07$ \x1b]133;B;aid=395\x07sleep 2\r\n\x1b]133;C;aid=395\x07",
    ],
    [
      "a foreign prompt at the same path",
      "\x1b]7;file://remote.example/task\x07\x1b]133;A\x07$ \x1b]133;B\x07",
    ],
  ])("discards a pending task port result after %s", async (_description, next) => {
    let resolveCheck!: (busy: boolean) => void;
    const verify = vi.fn<(port: number) => Promise<boolean>>().mockImplementation(
      () =>
        new Promise<boolean>((resolve) => {
          resolveCheck = resolve;
        }),
    );
    const { sessions, controller } = setup({
      spec: { kind: "local", project: "notes" },
      taskPortChecker: (folder: string) =>
        folder === "/task" ? { branch: "task/web", identity: "checkout-1", verify } : undefined,
    });
    const view = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const send = async (chunk: string) => {
      sessions.events.onOutput(new TextEncoder().encode(chunk));
      await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    };
    await send(
      "\x1b]7;file://localhost/task\x07\x1b]133;A\x07$ \x1b]133;B\x07go run .\r\n\x1b]133;C\x07" +
        "listen tcp 0.0.0.0:3000: bind: address already in use\r\n\x1b]133;D;1\x07",
    );
    expect(verify.mock.calls).toEqual([[3000]]);
    await send(next);
    resolveCheck(true);
    await Promise.resolve();
    expect(controller.getTaskPortConflict()).toBeUndefined();
    await expect.element(view.getByText(/A local check found/u)).not.toBeInTheDocument();
  });

  it("emits command completion from a hidden pane only on a shell end marker", async () => {
    const ended = vi.fn<() => void>();
    const { sessions, controller } = setup({ onCommandEnded: ended });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    controller.setWatched(false);
    sessions.events.onOutput(
      new TextEncoder().encode("\u001b]133;C\u0007plain output\u001b]133;D;0\u0007"),
    );
    await vi.waitFor(() => expect(ended).toHaveBeenCalledOnce());
  });

  it("marks a session that fails while hidden, not one that failed on screen", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    sessions.events.onExit(3);
    await vi.waitFor(() => expect(controller.status.kind).toBe("exited"));
    controller.setWatched(false);
    expect(controller.getActivity()).toBe("idle");

    const hidden = setup();
    await mount(hidden.controller);
    hidden.controller.setWatched(false);
    hidden.sessions.rejectOpen(new Error("no route"));
    await vi.waitFor(() => expect(hidden.controller.getActivity()).toBe("error"));
  });

  describe("after a lost connection", () => {
    beforeEach(() => {
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    });
    afterEach(() => vi.useRealTimers());

    it("waits for an explicit retry through focus, network recovery and time passing", async () => {
      const { sessions, controller } = await running("a1", "telnet");
      sessions.events.onExit(null, true);
      expect(controller.status).toMatchObject({ kind: "failed", afterLoss: true });
      globalThis.dispatchEvent(new Event("focus"));
      globalThis.dispatchEvent(new Event("online"));
      await vi.advanceTimersByTimeAsync(120_000);
      expect(sessions.opened).toHaveLength(1);

      controller.retry();
      controller.retry();
      expect(sessions.opened).toHaveLength(2);
      sessions.rejectOpen(offline());
      await vi.waitFor(() =>
        expect(controller.status).toMatchObject({ kind: "failed", afterLoss: true }),
      );
      expect(await wholeScreen(controller)).toContain("[connection lost]");
    });

    it("tells a plain agent's loss apart and starts a new agent only when asked", async () => {
      const request: AgentStartView = {
        hostId: "web",
        cli: "codex",
        args: ["--model", "fast"],
        projectId: null,
        folder: "/srv/app",
        executable: null,
      };
      const take = vi.fn<() => AgentStartView | undefined>(() => request);
      const { sessions, controller } = setup({
        spec: {
          kind: "plain-agent",
          label: "Codex",
          hostId: "web",
          hostLabel: "web",
          takeRequest: take,
        },
      });
      const view = await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      sessions.events.onOutput(new TextEncoder().encode("agent output\r\n"));
      sessions.events.onExit(null, true);

      expect(controller.status).toMatchObject({
        kind: "failed",
        afterLoss: true,
        agentLost: true,
        message: expect.stringContaining("The agent may still be running there"),
      });
      const screen = await wholeScreen(controller);
      expect(screen).toContain("agent output");
      expect(screen).toContain("[connection lost]");
      globalThis.dispatchEvent(new Event("focus"));
      globalThis.dispatchEvent(new Event("online"));
      await vi.advanceTimersByTimeAsync(120_000);
      expect(sessions.opened).toHaveLength(1);
      expect(take).toHaveBeenCalledTimes(1);

      await view.getByRole("button", { name: "Start new agent" }).click();
      expect(sessions.opened).toHaveLength(2);
      const again = sessions.opened[1]?.spec;
      expect(again).toMatchObject({ kind: "plain-agent", hostId: "web", hostLabel: "web" });
      if (again?.kind !== "plain-agent") throw new Error("not a plain agent");
      expect(again.takeRequest?.()).toEqual(request);
      expect(again.takeRequest?.()).toBeUndefined();
      expect(take).toHaveBeenCalledTimes(1);
    });

    it("keeps Start new agent after a rejected attempt and opens once per click", async () => {
      const request: AgentStartView = {
        hostId: "web",
        cli: "codex",
        args: [],
        projectId: null,
        folder: "/srv/app",
        executable: null,
      };
      const { sessions, controller } = setup({
        spec: {
          kind: "plain-agent",
          label: "Codex",
          hostId: "web",
          hostLabel: "web",
          takeRequest: () => request,
        },
      });
      const view = await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      sessions.events.onExit(null, true);
      const start = view.getByRole("button", { name: "Start new agent" });

      // The host is reconnecting: the backend refuses the new agent.
      await start.click();
      expect(sessions.opened).toHaveLength(2);
      sessions.rejectOpen(offline());
      await vi.waitFor(() =>
        expect(controller.status).toMatchObject({
          kind: "failed",
          afterLoss: true,
          agentLost: true,
        }),
      );
      // Nothing starts an agent on its own, and Retry replays nothing.
      controller.retry();
      globalThis.dispatchEvent(new Event("focus"));
      globalThis.dispatchEvent(new Event("online"));
      await vi.advanceTimersByTimeAsync(120_000);
      expect(sessions.opened).toHaveLength(2);

      // Reconnected, the person asks again and gets a new request.
      await start.click();
      expect(sessions.opened).toHaveLength(3);
      const third = sessions.opened[2]?.spec;
      if (third?.kind !== "plain-agent") throw new Error("not a plain agent");
      expect(third.takeRequest?.()).toEqual(request);
      expect(third.takeRequest?.()).toBeUndefined();
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      expect(sessions.opened).toHaveLength(3);
    });

    it("retries a create that made its session by attaching its key, never by creating again", async () => {
      const key = { instance: "tmux:4242:1700000000", runtimeId: "$3" };
      const { sessions, controller } = setup({
        spec: { kind: "runtime-new", hostId: "web", label: "web", name: "work" },
      });
      await mount(controller);
      expect(sessions.opened[0]?.spec.kind).toBe("runtime-new");
      // The host made the session, then the link dropped.
      sessions.events.runtime?.created({ key, witness: 1_700_000_005 });
      sessions.rejectOpen(offline());
      await vi.waitFor(() => expect(controller.status.kind).toBe("failed"));
      controller.retry();
      expect(sessions.opened).toHaveLength(2);
      expect(sessions.opened[1]?.spec).toMatchObject({
        kind: "runtime",
        hostId: "web",
        key,
        witness: 1_700_000_005,
      });
    });

    it("retries a create that made nothing as a create", async () => {
      const { sessions, controller } = setup({
        spec: { kind: "runtime-new", hostId: "web", label: "web" },
      });
      await mount(controller);
      sessions.rejectOpen(offline());
      await vi.waitFor(() => expect(controller.status.kind).toBe("failed"));
      controller.retry();
      expect(sessions.opened[1]?.spec.kind).toBe("runtime-new");
    });

    it("keeps the screen and drops keys typed before an explicit retry is running", async () => {
      const { sessions, controller } = await running("a5", "telnet");
      sessions.events.onExit(null, true);
      expect(controller.terminal.options.disableStdin).toBe(true);
      controller.type("ls\r");
      controller.retry();
      controller.type("pwd\r");
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      expect(controller.terminal.options.disableStdin).toBe(false);
      await vi.advanceTimersByTimeAsync(10);
      expect(sessions.session.write).not.toHaveBeenCalled();
      const screen = await wholeScreen(controller);
      expect(screen).toMatch(/\[connection lost\][\s\S]*\[connected again\]/u);
    });

    it("stays failed when the loss beats the retry's reply", async () => {
      const { sessions, controller } = await running("a3", "telnet");
      sessions.events.onExit(null, true);
      controller.retry();
      sessions.events.onExit(null, true);
      sessions.resolveOpen();
      await vi.advanceTimersByTimeAsync(120_000);
      expect(controller.status).toMatchObject({ kind: "failed", afterLoss: true });
      expect(sessions.opened).toHaveLength(2);
    });

    it("withdraws a question and closes a session that opens after tab close", async () => {
      const { sessions, controller } = await running("b4", "telnet");
      sessions.events.onExit(null, true);
      controller.retry();
      const answer = sessions.events.onPrompt?.({ kind: "password", endpoint: "ops@b4" });
      const signal = sessions.events.signal;
      expect(controller.getPrompt()).toBeDefined();
      controller.dispose();
      expect(signal?.aborted).toBe(true);
      await expect(answer).resolves.toEqual({ kind: "cancel" });
      sessions.resolveOpen();
      await vi.waitFor(() => expect(sessions.session.close).toHaveBeenCalledOnce());
    });

    it("leaves what the lost program set: the alternate screen, mouse reports, paste brackets", async () => {
      const { sessions, controller } = await running("d1");
      controller.terminal.write(
        "kept\r\n\u001b[?1049h\u001b[?1002h\u001b[?2004h\u001b]8;;https://a.test\u0007",
      );
      await wholeScreen(controller);
      expect(controller.terminal.buffer.active.type).toBe("alternate");
      sessions.events.onExit(null, true);
      const screen = await wholeScreen(controller);
      expect(controller.terminal.buffer.active.type).toBe("normal");
      expect(controller.terminal.modes.mouseTrackingMode).toBe("none");
      expect(controller.terminal.modes.bracketedPasteMode).toBe(false);
      expect(screen).toMatch(/kept[\s\S]*\[connection lost\]/u);
    });

    it("keeps the lost host link on a mosh exit", async () => {
      const { sessions, controller } = setup({
        spec: { kind: "mosh", hostId: "web", label: "web" },
      });
      await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      sessions.events.onExit(null, true);
      expect(controller.status).toEqual({ kind: "exited", code: null, lost: true });
      expect(sessions.opened).toHaveLength(1);
    });

    it("does not reconnect a serial line", async () => {
      const { sessions, controller } = setup({
        spec: {
          kind: "serial",
          port: {
            path: "/dev/ttyUSB0",
            baud: 115_200,
            dataBits: 8,
            parity: "none",
            stopBits: 1,
            flow: "none",
            encoding: null,
          },
        },
      });
      await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      sessions.events.onExit(null, true);
      expect(controller.status).toEqual({ kind: "exited", code: null });
    });
  });

  it("This computer has no reconnect: a lost shell of a project ends", async () => {
    const { sessions, controller } = setup({ spec: { kind: "local", project: "api" } });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    sessions.events.onExit(null, true);
    expect(controller.status).toEqual({ kind: "exited", code: null });
    controller.reconnectNow();
    expect(sessions.opened).toHaveLength(1);
  });

  it("types a snippet as keys", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    controller.type("uptime\r");
    await expect
      .poll(() => sessions.session.write.mock.calls.map(([data]) => data).join(""))
      .toBe("uptime\r");
  });

  it.each([true, false])("keeps Raw paste frames separate (plain agent %s)", async (agent) => {
    const spec: SessionSpec = {
      kind: "plain-agent",
      hostId: null,
      hostLabel: "This computer",
      label: "Claude",
    };
    const { sessions, controller } = setup(agent ? { spec } : {});
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    sessions.events.onOutput(new TextEncoder().encode("\x1b[?2004h"));
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));

    const blocked = deferred();
    sessions.session.write.mockImplementationOnce(() => blocked.promise);
    controller.terminal.input("s", true);
    try {
      await vi.waitFor(() => expect(sessions.session.write.mock.calls).toEqual([["s"]]));
      controller.terminal.input("c", true);
      controller.terminal.paste("ratch");
      controller.terminal.input("\x15", true);
      controller.terminal.input("\r", true);
      expect(sessions.session.write).toHaveBeenCalledTimes(1);
    } finally {
      blocked.resolve();
    }

    const frame = "\x1b[200~ratch\x1b[201~";
    const expected = agent ? ["s", "c", frame, "\x15\r"] : ["s", `c${frame}\x15\r`];
    await expect
      .poll(() => sessions.session.write.mock.calls.map(([data]) => data))
      .toEqual(expected);
  });

  it("removes escapes from inside a bracketed paste before the shell sees it", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    // The shell turns bracketed paste on, as bash and zsh do.
    controller.terminal.write("\u001b[?2004h");
    await vi.waitFor(() => expect(controller.terminal.modes.bracketedPasteMode).toBe(true));
    controller.terminal.paste("echo a\u001b[201~ rm -rf ~");
    await expect
      .poll(() => sessions.session.write.mock.calls.map(([data]) => data))
      .toContain("\u001b[200~echo a[201~ rm -rf ~\u001b[201~");
  });

  it("acknowledges output once xterm.js has parsed it", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));

    const acknowledged = deferred();
    let lastLineAtAck: string | undefined;
    sessions.session.acknowledge.mockImplementation(async () => {
      const buffer = controller.terminal.buffer.active;
      lastLineAtAck = buffer.getLine(buffer.baseY + buffer.cursorY)?.translateToString(true);
      acknowledged.resolve();
    });
    const output = bytes(ACK_THRESHOLD_BYTES);
    const suffix = bytesOf("\r\nparsed");
    output.set(suffix, output.length - suffix.length);
    sessions.events.onOutput(output);
    await acknowledged.promise;
    expect(lastLineAtAck).toBe("parsed");
    expect(sessions.session.acknowledge.mock.calls).toEqual([[ACK_THRESHOLD_BYTES]]);
  });

  it("acknowledges output that arrived before the session finished opening", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.events.onOutput(bytes(ACK_THRESHOLD_BYTES + 5));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(sessions.session.acknowledge).not.toHaveBeenCalled();

    sessions.resolveOpen();
    // Output reaches xterm.js in slices, so the ack covers the first
    // threshold's worth; the 5 bytes left over stay below the threshold.
    await expect
      .poll(() => sessions.session.acknowledge.mock.calls)
      .toEqual([[ACK_THRESHOLD_BYTES]]);
  });

  describe("Raw output credit across Chat handoff", () => {
    const key = { hostId: null, instance: "plain", runtimeId: "original" };
    const receiver = { key, generation: "handoff" };

    async function openRaw() {
      const { sessions, controller } = setup({
        spec: {
          kind: "plain-agent",
          hostId: null,
          hostLabel: "This computer",
          label: "Claude",
          key,
          conversation: { id: "conversation", cli: "claude-code", hostId: null },
        },
      });
      await mount(controller);
      sessions.resolveOpen();
      await vi.waitUntil(() => controller.status.kind === "running");
      const original = sessions.session;
      const replacement = {
        ...new FakeSessions().session,
        id: 2,
        agentKey: { ...key, runtimeId: "replacement" },
      } satisfies TerminalSession;
      const parse = async (length: number) => {
        sessions.events.onOutput(bytes(length));
        await vi.waitUntil(() => controller.outputSettled);
      };
      const resume = async () => {
        const opening = controller.resumeFromChat(receiver);
        sessions.resolveOpen(replacement);
        await opening;
        await controller.setChatInputLocked(false);
      };
      return { sessions, controller, original, replacement, parse, resume };
    }

    it("keeps the original PTY's partial batch when Chat trust is cancelled", async () => {
      const { controller, original, parse } = await openRaw();
      await parse(ACK_THRESHOLD_BYTES - 1);
      await controller.setChatInputLocked(true);
      await controller.setChatInputLocked(false);
      expect(original.acknowledge).not.toHaveBeenCalled();
      await parse(1);
      expect(original.acknowledge.mock.calls).toEqual([[ACK_THRESHOLD_BYTES]]);
      expect(controller.sessionId).toBe(original.id);
    });

    it.each([
      ["before", "B"],
      ["after", "AB"],
    ])("isolates a partial batch parsed %s the Raw replacement starts", async (when, lastLine) => {
      const { sessions, controller, original, replacement, parse } = await openRaw();
      await controller.setChatInputLocked(true);
      const retired = sessions.events;
      const output = bytes(ACK_THRESHOLD_BYTES - 1);
      output.set(bytesOf("\r\nA"), output.length - 3);
      retired.onOutput(output);
      // In the second case the scheduler still owns the old chunks when Raw reopens.
      if (when === "before") await vi.waitUntil(() => controller.outputSettled);
      const opening = controller.resumeFromChat(receiver);
      expect(controller.status.kind).toBe("starting");
      sessions.events.onOutput(bytesOf("B"));
      await vi.waitUntil(() => controller.outputSettled);
      const buffer = controller.terminal.buffer.active;
      const line = buffer.getLine(buffer.baseY + buffer.cursorY);
      expect(line?.translateToString(true)).toBe(lastLine);
      sessions.resolveOpen(replacement);
      await opening;
      await controller.setChatInputLocked(false);
      retired.onExit(0, false);
      expect(controller.status.kind).toBe("running");
      expect(controller.sessionId).toBe(replacement.id);
      expect(controller.outputSeen).toBe(1);
      expect(replacement.acknowledge).not.toHaveBeenCalled();
      await parse(ACK_THRESHOLD_BYTES - 1);
      expect(replacement.acknowledge.mock.calls).toEqual([[ACK_THRESHOLD_BYTES]]);
      expect(original.acknowledge).not.toHaveBeenCalled();
    });

    it("discards early credit from a failed Raw open before retry", async () => {
      const { sessions, controller, replacement, parse, resume } = await openRaw();
      await controller.setChatInputLocked(true);
      const failed = controller.resumeFromChat(receiver);
      await parse(ACK_THRESHOLD_BYTES);
      sessions.rejectOpen(new SessionCommandError({ code: "limit_reached", message: "No slot" }));
      await expect(failed).rejects.toThrow("No slot");
      expect(controller.status.kind).toBe("failed");
      expect(controller.inputLocked).toBe(true);
      await resume();
      expect(controller.status.kind).toBe("running");
      expect(replacement.acknowledge).not.toHaveBeenCalled();
      await parse(ACK_THRESHOLD_BYTES);
      expect(replacement.acknowledge.mock.calls).toEqual([[ACK_THRESHOLD_BYTES]]);
    });

    it.each(["resolves", "rejects"])(
      "keeps one replacement ACK in flight when the old one %s late",
      async (outcome) => {
        const { controller, original, replacement, parse, resume } = await openRaw();
        const old = deferred();
        const current = deferred();
        original.acknowledge.mockImplementationOnce(async () => {
          await old.promise;
          if (outcome === "rejects") throw new Error("old IPC failed");
        });
        replacement.acknowledge.mockReturnValueOnce(current.promise);
        await parse(ACK_THRESHOLD_BYTES);
        await parse(ACK_THRESHOLD_BYTES);
        expect(original.acknowledge.mock.calls).toEqual([[ACK_THRESHOLD_BYTES]]);
        await controller.setChatInputLocked(true);
        await resume();
        expect(replacement.acknowledge).not.toHaveBeenCalled();
        await parse(ACK_THRESHOLD_BYTES);
        expect(replacement.acknowledge.mock.calls).toEqual([[ACK_THRESHOLD_BYTES]]);
        await parse(ACK_THRESHOLD_BYTES);
        vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
        try {
          old.resolve();
          await vi.advanceTimersByTimeAsync(101);
          expect(replacement.acknowledge.mock.calls).toEqual([[ACK_THRESHOLD_BYTES]]);
          current.resolve();
          await vi.advanceTimersByTimeAsync(0);
          expect(replacement.acknowledge.mock.calls).toEqual([
            [ACK_THRESHOLD_BYTES],
            [ACK_THRESHOLD_BYTES],
          ]);
        } finally {
          vi.useRealTimers();
        }
      },
    );

    it("retires an already queued ACK retry when a new Raw PTY opens", async () => {
      const { controller, original, replacement, parse, resume } = await openRaw();
      const failedAck = deferred();
      original.acknowledge.mockImplementationOnce(async () => {
        await failedAck.promise;
        throw new Error("IPC failed");
      });
      await parse(ACK_THRESHOLD_BYTES);
      const logged = vi.spyOn(console, "error").mockImplementation(() => {});
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
      try {
        failedAck.resolve();
        await vi.advanceTimersByTimeAsync(0);
        expect(logged).toHaveBeenCalledOnce();
        await controller.setChatInputLocked(true);
        await resume();
        await vi.advanceTimersByTimeAsync(101);
        expect(replacement.acknowledge).not.toHaveBeenCalled();
      } finally {
        vi.useRealTimers();
        logged.mockRestore();
      }
      await parse(ACK_THRESHOLD_BYTES);
      expect(replacement.acknowledge.mock.calls).toEqual([[ACK_THRESHOLD_BYTES]]);
      expect(original.acknowledge.mock.calls).toEqual([[ACK_THRESHOLD_BYTES]]);
    });
  });

  it("never lets the terminal's own width size its pane", async () => {
    // A pane beside another in a row, as a split lays them out. If wide
    // content could push the pane wider, fit would add columns, the content
    // would widen again, and on macOS that loop ran 30 times a second.
    const { sessions, controller } = setup();
    const screen = await render(
      <div style={{ display: "flex", width: 600, height: 300 }}>
        <TerminalView controller={controller} className="flex-1" />
        <div style={{ flex: 1 }} />
      </div>,
    );
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const host = screen.getByTestId("terminal-host").element();
    const before = host.getBoundingClientRect().width;
    controller.terminal.resize(400, 24);
    await new Promise((resolve) => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    expect(host.getBoundingClientRect().width).toBe(before);
    expect(before).toBeLessThanOrEqual(300);
  });

  it("leaves as much room right of the text as left of it, its scrollbar in the right gutter", async () => {
    const { sessions, controller } = setup();
    const screen = await render(
      <div style={{ display: "flex", width: 600, height: 300 }}>
        <TerminalView controller={controller} className="flex-1" />
      </div>,
    );
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    // xterm keeps its scrollbar's width right of the last column; the host adds
    // no padding there, so the text has about as much room on either side.
    const host = getComputedStyle(screen.getByTestId("terminal-host").element());
    expect(host.paddingLeft).toBe("12px");
    expect(host.paddingRight).toBe("0px");
  });

  it("answers a cursor query that arrives before the session finishes opening", async () => {
    // Windows' ConPTY asks for the cursor position at startup and holds the
    // shell until the answer comes; it can come before `open` resolves.
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.events.onOutput(new TextEncoder().encode("\u001b[6n"));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(sessions.session.write).not.toHaveBeenCalled();
    sessions.resolveOpen();
    await expect
      .poll(() => sessions.session.write.mock.calls.map(([data]) => data.replace("\u001b", "ESC")))
      .toEqual([expect.stringMatching(/^ESC\[\d+;\d+R$/)]);
  });

  it("writes each plain agent reply separately and sends an identical Shift+F3 as a key", async () => {
    const { sessions, controller } = setup({
      spec: { kind: "plain-agent", hostId: null, hostLabel: "This computer", label: "Claude" },
    });
    const view = await mount(controller);
    const output = (data: string) => sessions.events.onOutput(new TextEncoder().encode(data));
    output("\x1b[1;2H\x1b[");
    output("6n");
    await new Promise<void>((done) => controller.terminal.write("", done));
    expect(sessions.session.writeReply).not.toHaveBeenCalled();
    const blocked = deferred();
    sessions.session.writeReply.mockImplementationOnce(() => blocked.promise);
    sessions.resolveOpen();
    try {
      await vi.waitFor(() =>
        expect(sessions.session.writeReply.mock.calls).toEqual([["\x1b[1;2R"]]),
      );
      await view.getByTestId("terminal-host").click();
      await userEvent.keyboard("{Shift>}{F3}{/Shift}");
      output("\x1b[c\x1b[>c\x1b[?6n");
      await new Promise<void>((done) => controller.terminal.write("", done));
      controller.terminal.input("\x1b[1;2R", false);
      expect(sessions.session.write).not.toHaveBeenCalled();
    } finally {
      blocked.resolve();
    }
    await vi.waitFor(() =>
      expect(sessions.session.write.mock.calls).toEqual([["\x1b[1;2R"], ["\x1b[1;2R"]]),
    );
    expect(sessions.session.writeReply.mock.calls).toEqual([
      ["\x1b[1;2R"],
      ["\x1b[?1;2c"],
      ["\x1b[>0;276;0c"],
      ["\x1b[?1;2R"],
    ]);
    const replies = sessions.session.writeReply.mock.invocationCallOrder;
    const keys = sessions.session.write.mock.invocationCallOrder;
    expect([replies[0], keys[0], ...replies.slice(1), keys[1]]).toEqual(
      [...replies, ...keys].toSorted((a, b) => a - b),
    );
  });

  it("drops a buffered Raw reply when the pane retires", async () => {
    const { sessions, controller } = setup({
      spec: { kind: "plain-agent", hostId: null, hostLabel: "This computer", label: "Claude" },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    await controller.setChatInputLocked(true);
    sessions.events.onOutput(new TextEncoder().encode("\x1b[>c"));
    await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    await controller.setChatInputLocked(false, "retire");
    controller.type("next");
    await vi.waitFor(() => expect(sessions.session.write.mock.calls).toEqual([["next"]]));
    expect(sessions.session.writeReply).not.toHaveBeenCalled();
  });

  it("answers only current Raw queries across the Chat input lock and the next cursor report", async () => {
    const key = { hostId: null, instance: "plain", runtimeId: "original" };
    const { sessions, controller } = setup({
      spec: {
        kind: "plain-agent",
        hostId: null,
        hostLabel: "This computer",
        label: "Claude",
        key,
        conversation: { id: "conversation", cli: "claude-code", hostId: null },
      },
    });
    const view = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const encoder = new TextEncoder();
    const retired = sessions.events;
    await controller.setChatInputLocked(true);
    // A parsed reply for the original PTY must not survive a successful handoff.
    retired.onOutput(encoder.encode("\x1b[c"));
    await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    expect(sessions.session.writeReply).not.toHaveBeenCalled();
    retired.onOutput(encoder.encode("\x1b[?6n\x1b[5n\x1b["));
    // Resume before xterm's scheduled parse of the old output.
    const resuming = controller.resumeFromChat({ key, generation: "handoff" });
    const replacement = new FakeSessions().session;
    replacement.id = 2;
    expect(controller.inputLocked).toBe(true);
    sessions.events.onOutput(encoder.encode("6n\x1b[5n\x1b[>c"));
    retired.onOutput(encoder.encode("\x1b[c"));
    await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    await view.getByTestId("terminal-host").click();
    await userEvent.keyboard("early{Shift>}{F3}{/Shift}");
    controller.terminal.input("\x1b[>0;276;0c", true);
    controller.terminal.input("\x1b[3;5R", false);
    expect(replacement.writeReply).not.toHaveBeenCalled();
    sessions.resolveOpen(replacement);
    await resuming;
    expect(controller.inputLocked).toBe(true);
    controller.terminal.input("still locked", true);
    await controller.setChatInputLocked(false);
    retired.onOutput(encoder.encode("\x1b[6n"));
    sessions.events.onOutput(encoder.encode("\x1b[3;5H\x1b[6n"));
    await vi.waitFor(() =>
      expect(replacement.writeReply.mock.calls).toEqual([["\x1b[>0;276;0c"], ["\x1b[3;5R"]]),
    );
    expect(replacement.write).not.toHaveBeenCalled();
    expect(replacement.writeBytes).not.toHaveBeenCalled();
    expect(sessions.session.writeReply).not.toHaveBeenCalled();
    expect(sessions.session.write).not.toHaveBeenCalled();
    await controller.setChatInputLocked(true);
    expect(controller.inputLocked).toBe(true);
  });

  it("drops an early device reply if Raw fails to open before a retry", async () => {
    const key = { hostId: null, instance: "plain", runtimeId: "original" };
    const { sessions, controller } = setup({
      spec: {
        kind: "plain-agent",
        hostId: null,
        hostLabel: "This computer",
        label: "Claude",
        key,
        conversation: { id: "conversation", cli: "claude-code", hostId: null },
      },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    await controller.setChatInputLocked(true);
    const receiver = { key, generation: "handoff" };
    const failed = controller.resumeFromChat(receiver);
    sessions.events.onOutput(new TextEncoder().encode("\x1b[>c"));
    await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    sessions.rejectOpen(new SessionCommandError({ code: "limit_reached", message: "No slot" }));
    await expect(failed).rejects.toThrow("No slot");
    expect(controller.inputLocked).toBe(true);
    expect(controller.terminal.options.disableStdin).toBe(true);
    const retry = controller.resumeFromChat(receiver);
    sessions.events.onOutput(new TextEncoder().encode("\x1b[1;2H\x1b[6n"));
    await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
    sessions.resolveOpen();
    await retry;
    await controller.setChatInputLocked(false);
    await vi.waitFor(() => expect(sessions.session.writeReply.mock.calls).toEqual([["\x1b[1;2R"]]));
    expect(sessions.session.write).not.toHaveBeenCalled();
  });

  it.each([
    sshTo("web"),
    { kind: "telnet", hostId: "web", label: "web" },
    { kind: "mosh", hostId: "web", label: "web" },
  ] satisfies SessionSpec[])(
    "discards desktop typing while a saved $kind session opens",
    async (spec) => {
      const { sessions, controller } = setup({ spec });
      const view = await mount(controller);
      const connecting = view
        .getByRole("status")
        .filter({ hasText: "Type after the session opens." });
      await expect.element(connecting).toBeVisible();
      await view.getByTestId("terminal-host").click();
      await userEvent.keyboard("early{Enter}");
      expect(sessions.session.write).not.toHaveBeenCalled();

      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      await expect.element(connecting).not.toBeInTheDocument();
      await userEvent.keyboard("ready{Enter}");
      await expect
        .poll(() => sessions.session.write.mock.calls.map(([data]) => data).join(""))
        .toBe("ready\r");
    },
  );

  it("drops input typed before a session that fails to open", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    controller.terminal.input("ls\r");
    sessions.rejectOpen(new SessionCommandError({ code: "launch_failed", message: "no shell" }));
    await vi.waitFor(() => expect(controller.status.kind).toBe("failed"));
    expect(sessions.session.write).not.toHaveBeenCalled();
  });

  it("keeps other panes' output flowing when a pane closes in the middle of its turn", async () => {
    // A watchdog too slow to matter: only closing can hand the turn on.
    const output = new OutputScheduler({ slice: 4096, direct: 4096, turnMs: 6, stallMs: 60_000 });
    const first = setup({ output });
    const second = setup({ output });
    await mount(first.controller);
    await mount(second.controller);
    first.sessions.resolveOpen();
    second.sessions.resolveOpen();
    first.sessions.events.onOutput(bytes(4 * ACK_THRESHOLD_BYTES));
    second.sessions.events.onOutput(bytes(ACK_THRESHOLD_BYTES));
    const writes = vi.spyOn(first.controller.terminal, "write");
    first.controller.dispose();
    await expect
      .poll(() => second.sessions.session.acknowledge.mock.calls)
      .toEqual([[ACK_THRESHOLD_BYTES]]);
    // What the closed pane still had queued never reaches its terminal.
    expect(writes).not.toHaveBeenCalled();
  });

  it("drops a repeat count that would hang the terminal and keeps parsing", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    // Padded past the direct-write size so it takes a scheduled turn.
    const payload = `${"x".repeat(5000)}\r\nA\u001b[2147483647b\r\nafter\u001b[3b`;
    sessions.events.onOutput(new TextEncoder().encode(payload));
    await expect
      .poll(() => {
        const { buffer } = controller.terminal;
        const last = buffer.active.getLine(buffer.active.baseY + buffer.active.cursorY);
        return last?.translateToString(true);
      })
      .toBe("afterrrr");
  });

  it("shows the exit code when the shell ends", async () => {
    const { sessions, controller } = setup();
    const screen = await mount(controller);
    sessions.resolveOpen();
    sessions.events.onExit(3);
    await expect
      .element(screen.getByRole("status"))
      .toHaveTextContent("Process exited with code 3");
  });

  it("shows why the shell failed to start", async () => {
    const { sessions, controller } = setup();
    const screen = await mount(controller);
    sessions.rejectOpen(
      new SessionCommandError({ code: "launch_failed", message: "no such shell" }),
    );
    await expect
      .element(screen.getByRole("status"))
      .toHaveTextContent("Could not start the shell: no such shell");
  });

  it("opens what it was created with", async () => {
    const sessions = new FakeSessions();
    const spec: SessionSpec = {
      kind: "host",
      hostId: "h1",
      label: "db",
      target: { destination: { user: "a", host: "db", port: 2222 }, route: { kind: "direct" } },
    };
    const controller = new TerminalController(sessions, { spec });
    controllers.push(controller);
    expect(controller.defaultTitle).toBe("db");
    await mount(controller);
    expect(sessions.opened[0]?.spec).toBe(spec);
  });

  it("shows prompts one at a time and returns each answer", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    const ask = sessions.events.onPrompt;
    if (!ask) throw new Error("no prompt handler");
    const first = ask({ kind: "password", endpoint: "a@db" });
    const second = ask({ kind: "passphrase", keyPath: "/k" });
    expect(controller.getPrompt()?.kind).toBe("password");
    controller.answer({ kind: "secret", value: "pw" });
    await expect(first).resolves.toEqual({ kind: "secret", value: "pw" });
    expect(controller.getPrompt()?.kind).toBe("passphrase");
    controller.answer({ kind: "cancel" });
    await expect(second).resolves.toEqual({ kind: "cancel" });
    expect(controller.getPrompt()).toBeUndefined();
  });

  it("cancels waiting prompts when disposed or when the connect fails", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    const pending = sessions.events.onPrompt?.({ kind: "password", endpoint: "a@db" });
    sessions.rejectOpen(new SessionCommandError({ code: "connect_failed", message: "down" }));
    await expect(pending).resolves.toEqual({ kind: "cancel" });
    expect(controller.getPrompt()).toBeUndefined();

    controller.retry();
    const signal = sessions.events.signal;
    const later = sessions.events.onPrompt?.({ kind: "password", endpoint: "a@db" });
    controller.dispose();
    expect(signal?.aborted).toBe(true);
    await expect(later).resolves.toEqual({ kind: "cancel" });
  });

  it("shows the security key's touch notice until the backend withdraws it", async () => {
    const { sessions, controller } = setup();
    const view = await mount(controller);
    const withdrawn = new AbortController();
    const touch = sessions.events.onPrompt?.(
      { kind: "securityKeyTouch", keyPath: "~/.ssh/id_ed25519_sk" },
      withdrawn.signal,
    );
    await expect.element(view.getByTestId("security-key-touch")).toBeVisible();
    // The key answered: the notice goes, and nothing is answered.
    withdrawn.abort();
    await expect(touch).resolves.toEqual({ kind: "cancel" });
    await expect.element(view.getByTestId("security-key-touch")).not.toBeInTheDocument();
    expect(controller.getPrompt()).toBeUndefined();

    // Off screen, the notice marks the tab waiting until it is withdrawn.
    controller.setWatched(false);
    const hidden = new AbortController();
    void sessions.events.onPrompt?.(
      { kind: "securityKeyTouch", keyPath: "~/.ssh/id_ed25519_sk" },
      hidden.signal,
    );
    expect(controller.getActivity()).toBe("waiting");
    hidden.abort();
    expect(controller.getActivity()).toBe("idle");
    controller.setWatched(true);

    // A PIN is typed and sent as a secret.
    const pin = sessions.events.onPrompt?.({
      kind: "securityKeyPin",
      keyPath: "~/.ssh/id_ed25519_sk",
    });
    await view.getByLabelText("PIN").fill("1234");
    await userEvent.keyboard("{Enter}");
    await expect(pin).resolves.toEqual({ kind: "secret", value: "1234" });
  });

  it("retries after a failed start and only then", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    controller.retry();
    expect(sessions.opened).toHaveLength(1);
    sessions.rejectOpen(new SessionCommandError({ code: "auth_failed", message: "no" }));
    await vi.waitFor(() =>
      expect(controller.status).toEqual({ kind: "failed", message: "no", code: "auth_failed" }),
    );
    controller.retry();
    expect(controller.status.kind).toBe("starting");
    expect(sessions.opened).toHaveLength(2);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
  });

  it("puts the prompt dialog over the pane and answers from it", async () => {
    const sessions = new FakeSessions();
    const controller = new TerminalController(sessions, {
      spec: {
        kind: "host",
        hostId: "h1",
        label: "db",
        target: { destination: { user: "a", host: "db", port: 22 }, route: { kind: "direct" } },
      },
    });
    controllers.push(controller);
    const screen = await mount(controller);
    const answer = sessions.events.onPrompt?.({
      kind: "unknownHostKey",
      host: "db",
      port: 22,
      algorithm: "ssh-ed25519",
      fingerprint: "SHA256:abc",
      certificateExpected: true,
    });
    await expect.element(screen.getByRole("dialog", { name: "New host: db" })).toBeVisible();
    await expect.element(screen.getByText("SHA256:abc")).toBeVisible();
    await expect.element(screen.getByText(/did not present a certificate/)).toBeVisible();
    await expect.element(screen.getByRole("button", { name: "Cancel" })).toHaveFocus();
    // Shortcuts that refocus the active pane must not pull focus from the prompt.
    controller.focus();
    await expect.element(screen.getByRole("button", { name: "Cancel" })).toHaveFocus();
    // A DOM click: these tests run without the app's CSS, so the overlay is
    // in normal flow and never "stable" for a pointer click. The end-to-end
    // test clicks it for real.
    const trust = screen.getByRole("button", { name: "Trust and remember" }).element();
    if (!(trust instanceof HTMLElement)) throw new Error("not a button");
    trust.click();
    await expect(answer).resolves.toEqual({ kind: "trustHostKey", remember: true });
    await expect.element(screen.getByRole("dialog")).not.toBeInTheDocument();
  });

  it("explains a changed host key and offers no retry", async () => {
    const sessions = new FakeSessions();
    const controller = new TerminalController(sessions, {
      spec: {
        kind: "host",
        hostId: "h1",
        label: "db",
        target: { destination: { user: "a", host: "db", port: 22 }, route: { kind: "direct" } },
      },
    });
    controllers.push(controller);
    const screen = await mount(controller);
    sessions.rejectOpen(
      new SessionCommandError({ code: "host_key_changed", message: "recorded at kh:3" }),
    );
    await expect
      .element(screen.getByRole("heading", { name: "Warning: the host key for db has changed" }))
      .toBeVisible();
    await expect.element(screen.getByText("recorded at kh:3")).toBeVisible();
    expect(screen.getByRole("button", { name: "Try again" }).query()).toBeNull();
  });

  it("names a refused jump host from the class the backend gives", async () => {
    const sessions = new FakeSessions();
    const controller = new TerminalController(sessions, {
      spec: {
        kind: "host",
        hostId: "h1",
        label: "db",
        target: { destination: { user: "a", host: "db", port: 22 }, route: { kind: "direct" } },
      },
    });
    controllers.push(controller);
    const screen = await mount(controller);
    sessions.rejectOpen(
      new SessionCommandError({
        code: "connect_failed",
        message: "jump host bastion refused the forward",
        class: "proxyOrJump",
      }),
    );
    await expect
      .element(screen.getByRole("heading", { name: "Could not reach db through its jump host" }))
      .toBeVisible();
    await expect.element(screen.getByRole("alert")).toHaveAttribute("data-class", "proxyOrJump");
    await expect.element(screen.getByRole("button", { name: "Try again" })).toBeVisible();
  });

  it("closes the session on dispose, not on unmount", async () => {
    const { sessions, controller } = setup();
    const screen = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    await screen.unmount();
    expect(sessions.session.close).not.toHaveBeenCalled();
    controller.dispose();
    expect(sessions.session.close).toHaveBeenCalledOnce();
  });

  it("closes a session that finishes opening after dispose", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    controller.dispose();
    sessions.resolveOpen();
    await expect.poll(() => sessions.session.close.mock.calls.length).toBe(1);
  });

  it("retries an acknowledgement whose call failed instead of losing it", async () => {
    const { sessions, controller } = setup();
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    sessions.session.acknowledge.mockRejectedValueOnce(new Error("ipc down"));
    const consoleError = vi.spyOn(console, "error").mockImplementation(() => {});

    sessions.events.onOutput(bytes(ACK_THRESHOLD_BYTES));
    await expect
      .poll(() => sessions.session.acknowledge.mock.calls)
      .toEqual([[ACK_THRESHOLD_BYTES], [ACK_THRESHOLD_BYTES]]);
    consoleError.mockRestore();
  });

  it(
    "keeps rendering on the DOM renderer after the WebGL context is lost",
    { timeout: 10_000 },
    async () => {
      const { sessions, controller } = setup({ renderer: "webgl" });
      const screen = await mount(controller);
      sessions.resolveOpen();
      // The addon loads on demand; headless Chromium provides WebGL2 via SwiftShader.
      await expect.poll(() => controller.rendererKind).toBe("webgl");
      const gl = [...screen.container.querySelectorAll("canvas")]
        .map((canvas) => canvas.getContext("webgl2"))
        .find((context) => context !== null);
      expect(gl).toBeDefined();
      const info = gl?.getExtension("WEBGL_debug_renderer_info");
      const adapter: unknown = info && gl?.getParameter(info.UNMASKED_RENDERER_WEBGL);
      expect(typeof adapter).toBe("string");
      expect(windowsAdapterName(controller.terminal.element)).toBe(adapter);
      const loseContext = gl?.getExtension("WEBGL_lose_context");
      expect(loseContext).toBeDefined();
      loseContext?.loseContext();
      // The addon waits 3 s for the context to come back before giving it up.
      await expect.poll(() => controller.rendererKind, { timeout: 5000 }).toBe("dom");

      controller.terminal.write("after-context-loss");
      await expect
        .poll(() => screen.container.querySelector(".xterm-rows")?.textContent ?? "")
        .toContain("after-context-loss");
    },
  );
});

/** Every line of the buffer, once what was written is parsed. */
async function wholeScreen(controller: TerminalController): Promise<string> {
  const write = { parsed: false };
  controller.terminal.write("", () => {
    write.parsed = true;
  });
  // xterm.js parses on a timer, which fake timers hold.
  for (let i = 0; i < 100 && !write.parsed; i += 1) {
    // oxlint-disable-next-line no-await-in-loop -- waits for xterm.js, one tick at a time
    await (vi.isFakeTimers()
      ? vi.advanceTimersByTimeAsync(5)
      : new Promise((r) => setTimeout(r, 5)));
  }
  const buffer = controller.terminal.buffer.active;
  const lines: string[] = [];
  for (let y = 0; y < buffer.length; y += 1) {
    lines.push(buffer.getLine(y)?.translateToString(true) ?? "");
  }
  return lines.join("\n");
}

function screenText(controller: TerminalController): string {
  return controller.terminal.buffer.active.getLine(0)?.translateToString(true) ?? "";
}

/** Types `line` and presses Enter. */
async function submit(controller: TerminalController, line: string) {
  controller.focus();
  await userEvent.keyboard(line);
  await expect.poll(() => screenText(controller).endsWith(line)).toBe(true);
  await userEvent.keyboard("{Enter}");
}

describe("TerminalController on a prod host", () => {
  const HOST: SessionSpec = {
    kind: "host",
    hostId: "db",
    label: "db-prod",
    target: {
      destination: { user: "ops", host: "db", port: 22 },
      route: { kind: "direct" },
    },
  };

  /** A connected pane on `HOST`, whose prod tag `toggle` turns on and off. */
  async function connected(record?: (entry: RecordedCommand) => void) {
    let listener: (() => void) | undefined;
    const mark = {
      on: true,
      prod: () => mark.on,
      subscribe: (next: () => void) => {
        listener = next;
        return () => {
          listener = undefined;
        };
      },
    };
    const { sessions, controller } = setup({
      spec: HOST,
      prod: mark,
      ...(record ? { beginRecord: () => record } : {}),
    });
    // The shell echoes what it is sent, as a remote one does.
    sessions.session.write.mockImplementation(async (data) => {
      controller.terminal.write(data === "\r" ? "\r\n$ " : data);
    });
    const view = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const writes = () => sessions.session.write.mock.calls.map(([data]) => data);
    const toggle = (on: boolean) => {
      mark.on = on;
      listener?.();
    };
    return { controller, view, writes, toggle };
  }

  it("draws nothing in the terminal area to mark a prod host", async () => {
    const { controller, view } = await connected();
    expect(controller.prod).toBe(true);
    expect(view.getByTestId("prod-status").query()).toBeNull();
    expect(view.container.textContent).not.toContain("PROD");
  });

  it("follows the host's prod tag for its visual cue", async () => {
    const { controller, toggle } = await connected();
    const seen = vi.fn<() => void>();
    const stop = controller.subscribeProd(seen);
    toggle(false);
    expect(seen).toHaveBeenCalledTimes(1);
    expect(controller.prod).toBe(false);
    stop();
  });

  it("runs a typed command at Enter without asking, and records it once", async () => {
    const recorded: RecordedCommand[] = [];
    const { controller, view, writes } = await connected((entry) => recorded.push(entry));
    controller.terminal.write("$ ");
    await submit(controller, "rm -rf /srv");
    await expect.poll(writes).toContain("\r");
    expect(view.getByRole("dialog").query()).toBeNull();
    controller.dispose();
    expect(recorded.map((entry) => entry.command)).toEqual(["rm -rf /srv"]);
  });

  it("types a snippet without asking", async () => {
    const { controller, view, writes } = await connected();
    controller.type("systemctl restart nginx\r");
    await expect.poll(writes).toContain("systemctl restart nginx\r");
    expect(view.getByRole("dialog").query()).toBeNull();
  });
});

/** An SSH pane whose session's saved host has a login password. */
async function withFill(
  offer: { identity: string | null; login: string } | null = {
    identity: "deploy",
    login: "ops@db.example",
  },
  early = "",
) {
  const recorded: RecordedCommand[] = [];
  const { sessions, controller } = setup({
    spec: sshTo("db.example"),
    beginRecord: () => (entry) => {
      recorded.push(entry);
    },
  });
  const fillOffer = vi.fn<NonNullable<TerminalSession["fillOffer"]>>(async () => offer);
  const fillPassword = vi.fn<NonNullable<TerminalSession["fillPassword"]>>(async () => {});
  Object.assign(sessions.session, { fillOffer, fillPassword });
  const view = await mount(controller);
  const show = (text: string) => sessions.events.onOutput(new TextEncoder().encode(text));
  // Output may come before `open` returns: the banner, the motd.
  if (early) show(early);
  sessions.resolveOpen();
  await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
  return { sessions, controller, fillOffer, fillPassword, show, view, recorded };
}

const OFFER = { kind: "offer", identity: "deploy", login: "ops@db.example" } as const;

describe("TerminalController filling a password from the vault", () => {
  it("a matching prompt waits for the password chip click without rendering or echoing secret input", async () => {
    const { controller, sessions, view, show, fillPassword, recorded } = await withFill();
    show("$ sudo pwd\r\n[sudo] password for ops: ");
    const chip = view.getByRole("button", { name: "Type the password of deploy (ops@db.example)" });
    await expect.element(chip).toBeVisible();
    expect(fillPassword).not.toHaveBeenCalled();
    const before = screenText(controller);
    await chip.click();
    await vi.waitFor(() => expect(fillPassword).toHaveBeenCalledOnce());
    expect(sessions.session.write).not.toHaveBeenCalled();
    expect(screenText(controller)).toBe(before);
    expect(recorded).toEqual([]);
  });

  it("offers at a password prompt and types it with all the output it saw", async () => {
    const banner = "Welcome to db.example\r\n";
    const { controller, fillPassword, show } = await withFill(undefined, banner);
    show("$ sudo ls\r\n[sudo] password for ops: ");
    await vi.waitFor(() => expect(controller.getFill()).toEqual(OFFER));
    expect(await controller.fillPassword()).toBe("filled");
    const seen = banner.length + "$ sudo ls\r\n[sudo] password for ops: ".length;
    expect(fillPassword).toHaveBeenCalledWith(seen);
    // Typed once: the same prompt is not offered again.
    expect(controller.getFill()).toBeUndefined();
    expect(await controller.fillPassword()).toBe("none");
  });

  it("offers again at a prompt asked again, even one that looks the same", async () => {
    const { controller, show } = await withFill();
    show("[sudo] password for ops: ");
    await vi.waitFor(() => expect(controller.getFill()).toEqual(OFFER));
    expect(await controller.fillPassword()).toBe("filled");
    show("\r\nSorry, try again.\r\n[sudo] password for ops: ");
    await vi.waitFor(() => expect(controller.getFill()).toEqual(OFFER));
  });

  it("offers nothing for a passphrase, a code, a new password, or a question", async () => {
    const { controller, fillOffer, show } = await withFill();
    for (const prompt of [
      "Enter passphrase for key '/home/ops/.ssh/id_ed25519': ",
      "\r\nOne-time password (OATH) for `ops': ",
      "\r\nNew password: ",
      "\r\nPassword: ",
      "\r\nYour password has expired. Change it now? [y/N]? ",
    ]) {
      show(prompt);
      // oxlint-disable-next-line no-await-in-loop -- one prompt after another
      await new Promise((resolve) => setTimeout(resolve, 120));
    }
    expect(fillOffer).not.toHaveBeenCalled();
    expect(controller.getFill()).toBeUndefined();
  });

  it("takes the offer back once anything is typed on the line, broadcast keys too", async () => {
    const { controller, show } = await withFill();
    show("[sudo] password for ops: ");
    await vi.waitFor(() => expect(controller.getFill()).toEqual(OFFER));
    controller.typeShared("abc");
    await vi.waitFor(() => expect(controller.getFill()).toBeUndefined());
    expect(await controller.fillPassword()).toBe("none");
  });

  it("offers nothing on a session that is not a saved host's", async () => {
    const { controller, show } = await withFill(null);
    show("[sudo] password for ops: ");
    await new Promise((resolve) => setTimeout(resolve, 150));
    expect(controller.getFill()).toBeUndefined();
  });

  it("with scrollback full, offers a repeated prompt and warns of no echo after an answer", async () => {
    const { controller, show, fillPassword, sessions } = await withFill();
    show(`${Array.from({ length: 10_100 }, (_, i) => `line ${i}`).join("\r\n")}\r\n`);
    show("[sudo] password for ops: ");
    await vi.waitFor(() => expect(controller.getFill()).toEqual(OFFER));
    expect(await controller.fillPassword()).toBe("filled");
    expect(fillPassword).toHaveBeenCalledTimes(1);
    // The user's Enter; the command's output lands where the prompt was.
    sessions.events.onOutput(new TextEncoder().encode("\r\nfile1 file2\r\nops@db:~$ "));
    await new Promise((resolve) => setTimeout(resolve, 600));
    expect(controller.getFill()).toBeUndefined();
    show("sudo ls\r\n[sudo] password for ops: ");
    await vi.waitFor(() => expect(controller.getFill()).toEqual(OFFER));
  });

  it("offers again when the backend saw output the pane had not", async () => {
    const { controller, show, fillPassword } = await withFill();
    show("[sudo] password for ops: ");
    await vi.waitFor(() => expect(controller.getFill()).toEqual(OFFER));
    fillPassword.mockRejectedValueOnce(
      new SessionCommandError({ code: "cancelled", message: "the session showed more" }),
    );
    expect(await controller.fillPassword()).toBe("failed");
    await vi.waitFor(() => expect(controller.getFill()).toEqual(OFFER));
    expect(await controller.fillPassword()).toBe("filled");
  });

  it("says when the vault must be unlocked, and why else nothing was typed", async () => {
    const { controller, fillPassword, show } = await withFill({
      identity: null,
      login: "ops@db.example",
    });
    show("[sudo] password for ops: ");
    await vi.waitFor(() => expect(controller.getFill()?.kind).toBe("offer"));
    fillPassword.mockRejectedValueOnce(
      new SessionCommandError({ code: "vault_locked", message: "the vault is locked" }),
    );
    expect(await controller.fillPassword()).toBe("locked");
    fillPassword.mockRejectedValueOnce(
      new SessionCommandError({
        code: "invalid_argument",
        message: "the host was edited since this session opened",
      }),
    );
    expect(await controller.fillPassword()).toBe("failed");
    expect(controller.getFill()).toMatchObject({
      kind: "failed",
      message: "the host was edited since this session opened",
    });
    // The line changes: the message goes.
    show("\r\n$ ");
    await vi.waitFor(() => expect(controller.getFill()).toBeUndefined());
  });

  it("warns when the host shows what was typed, until the line changes", async () => {
    const { controller, show, fillPassword } = await withFill();
    show("[sudo] password for ops: ");
    await vi.waitFor(() => expect(controller.getFill()).toEqual(OFFER));
    // A host that echoes, quickly: what the vault typed comes back at once.
    fillPassword.mockImplementationOnce(async () => show("hunter2"));
    expect(await controller.fillPassword()).toBe("filled");
    await vi.waitFor(() => expect(controller.getFill()?.kind).toBe("echoed"));
    show("\u0015\r\n$ ");
    await vi.waitFor(() => expect(controller.getFill()).toBeUndefined());
  });

  it("does not warn when the prompt shows a star for each key", async () => {
    const { controller, show, fillPassword } = await withFill();
    show("[sudo] password for ops: ");
    await vi.waitFor(() => expect(controller.getFill()).toEqual(OFFER));
    fillPassword.mockImplementationOnce(async () => show("*******"));
    expect(await controller.fillPassword()).toBe("filled");
    await new Promise((resolve) => setTimeout(resolve, 600));
    expect(controller.getFill()).toBeUndefined();
  });
});

const writtenTo = (sessions: FakeSessions) =>
  sessions.session.write.mock.calls.map(([data]) => data).join("");

/** An SSH pane whose shell marks its prompt, waiting at one. */
async function marked() {
  const { sessions, controller } = await running("db.example");
  const show = async (text: string) => {
    sessions.events.onOutput(new TextEncoder().encode(text));
    await new Promise<void>((resolve) => controller.terminal.write("", resolve));
  };
  await show("\u001b]133;A\u0007$ \u001b]133;B\u0007");
  // The new pane still fits its grid; a resize would close a completion list.
  await settledSize(controller);
  return { sessions, controller, show };
}

describe("TerminalController completing the command being typed", () => {
  it.each([false, true])(
    "reads the marked working directory and types only an accepted path suffix (SSH %s)",
    async (remote) => {
      const list = vi.fn<PathSource["list"]>(async () => ({
        entries: [
          { rawName: "notes", kind: "dir" },
          { rawName: "note.md", kind: "file" },
          { rawName: "note;exit", kind: "file" },
        ],
      }));
      const scope = { project: "project-a", root: "/work", host: remote ? "db.example" : null };
      const { controller, sessions } = setup({
        spec: remote ? sshTo("db.example") : { kind: "local", project: "project-a" },
        paths: { current: () => scope, list },
      });
      await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      const show = async (text: string) => {
        sessions.events.onOutput(new TextEncoder().encode(text));
        await new Promise<void>((done) => controller.terminal.write("", done));
      };
      await show(
        `\x1b]133;A;cl=m;aid=17\x07\x1b]7;file://${remote ? "canonical.db.example" : "workstation-9"}/work/src\x1b\\\x1b]133;P;k=i\x07$ \x1b]133;B\x07cat ./no`,
      );
      expect(list).not.toHaveBeenCalled();
      // The new pane still fits its grid; a resize would drop the request.
      await settledSize(controller);
      expect(await controller.complete()).toBe(true);
      expect(list.mock.calls).toEqual([["project-a", "src"]]);
      expect(controller.getCompletion()?.items.map((item) => item.name)).toEqual([
        "./notes/",
        "./note.md",
      ]);
      controller.acceptCompletion(0);
      await expect.poll(() => writtenTo(sessions)).toBe("tes/");
      await show(
        "\r\n\x1b]133;C\x07\x1b]7;file://db.example/work/other\x07\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b]133;B\x07cat ./no",
      );
      expect(await controller.complete()).toBe(false);
      await show("\r\n\x1b]133;A\x07\x1b]7;file:///work/src\x07$ \x1b]133;B\x07cat ./no");
      expect(await controller.complete()).toBe(false);
      const named = remote ? "db.example" : "localhost";
      await show(
        "\r\n\x1b]133;A\x07\x1b]7;file://" + named + "/work/src\x07$ \x1b]133;B\x07cat ./no",
      );
      expect(await controller.complete()).toBe(true);
      controller.acceptCompletion(1);
      await expect.poll(() => writtenTo(sessions)).toBe("tes/te.md ");
      await show("\r\n\x1b]133;A\x07$ \x1b]133;B\x07cat ./no");
      expect(await controller.complete()).toBe(false);
      await show(
        "\r\n\x1b]133;A\x07\x1b]7;file://different-host/work/src\x07$ \x1b]133;B\x07cat ./no",
      );
      expect(await controller.complete()).toBe(false);
      expect(list).toHaveBeenCalledTimes(2);
    },
  );

  it.each([false, true])(
    "serves the newest shortcut while a directory is loading (another directory %s)",
    async (otherFolder) => {
      const held = deferred();
      const list = vi.fn<PathSource["list"]>(async () => ({
        entries: [{ rawName: "notes.md", kind: "file" }],
      }));
      list.mockImplementationOnce(async () => {
        await held.promise;
        return { entries: [{ rawName: "notes.md", kind: "file" }] };
      });
      const { sessions, controller } = setup({
        spec: sshTo("db.example"),
        paths: { current: () => ({ project: "db", host: "db.example", root: "/work" }), list },
      });
      await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      const show = async (s: string) => {
        sessions.events.onOutput(new TextEncoder().encode(s));
        await new Promise<void>((done) => controller.terminal.write("", done));
      };
      await show("\x1b]133;A\x07\x1b]7;file://db.example/work/src\x07$ \x1b]133;B\x07cat n");
      const old = controller.complete();
      await vi.waitFor(() => expect(list).toHaveBeenCalledOnce());
      await show(otherFolder ? "ested/no" : "o");
      const latest = controller.complete();
      held.resolve();
      expect(await old).toBe(false);
      expect(await latest).toBe(true);
      expect(list.mock.calls).toEqual(
        otherFolder
          ? [
              ["db", "src"],
              ["db", "src/nested"],
            ]
          : [["db", "src"]],
      );
      controller.acceptCompletion();
      await expect.poll(() => writtenTo(sessions)).toBe("tes.md ");
    },
  );

  it.each([
    "same word",
    "append after listing",
    "erase before listing",
    "erase after listing",
    "different prompt",
    "different project",
    "different folder",
    "different argument",
  ])(
    "uses the echo that arrives after the second shortcut and before the shared listing (%s)",
    async (change) => {
      const held = deferred();
      const list = vi.fn<PathSource["list"]>(async () => {
        await held.promise;
        return {
          entries: [
            { rawName: "nine.md", kind: "file" },
            { rawName: "notes.md", kind: "file" },
          ],
        };
      });
      let project = "server-project";
      const scope = vi.fn<PathSource["current"]>(() => ({
        project,
        host: "db.example",
        root: "/work",
      }));
      const { sessions, controller } = setup({
        spec: sshTo("db.example"),
        paths: { current: scope, list },
      });
      await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      const show = async (s: string) => {
        sessions.events.onOutput(new TextEncoder().encode(s));
        await new Promise<void>((done) => controller.terminal.write("", done));
      };
      const prompt = "\x1b]133;A\x07\x1b]7;file://db.example/work/src\x07$ \x1b]133;B\x07";
      const erase = change.startsWith("erase");
      const listingFirst = change.endsWith("after listing");
      const key = erase ? "\x7f" : "o";
      await show(prompt + (erase ? "cat no" : "cat n"));
      const first = controller.complete();
      await vi.waitFor(() => expect(list).toHaveBeenCalledOnce());
      controller.type(key);
      await expect.poll(() => writtenTo(sessions)).toBe(key);
      let settled = false;
      const latest = controller.complete().then((opened) => {
        settled = true;
        return opened;
      });
      const beforeEcho: boolean[] = [];
      if (listingFirst) {
        held.resolve();
        await first;
        // Drain the completed listing callbacks without delivering any terminal output.
        await new Promise<void>((resolve) => setTimeout(resolve, 0));
        beforeEcho.push(controller.getCompletion() === undefined && !settled);
        // An OSC title changes host output without echoing the edit.
        await show("\x1b]2;still waiting\x07");
        beforeEcho.push(controller.getCompletion() === undefined && !settled);
      }
      expect(beforeEcho).toEqual(listingFirst ? [true, true] : []);
      await show(erase ? "\b \b" : "o");
      if (change === "different prompt") await show("\r\n" + prompt + "cat no");
      if (change === "different project") project = "replacement";
      if (change === "different folder") await show("/other");
      if (change === "different argument") await show(" no");
      if (!listingFirst) held.resolve();
      expect(await first).toBe(false);
      const expected = erase ? ["nine.md", "notes.md"] : ["notes.md"];
      const opened = change === "same word" || listingFirst || erase;
      expect(await latest).toBe(opened);
      expect(list.mock.calls).toEqual([["server-project", "src"]]);
      expect(controller.getCompletion()?.items.map((item) => item.name) ?? []).toEqual(
        opened ? expected : [],
      );
      controller.acceptCompletion();
      const suffix = erase ? "ine.md " : "tes.md ";
      await expect.poll(() => writtenTo(sessions)).toBe(key + (opened ? suffix : ""));
    },
  );

  describe.each(["listing first", "echo first"])("%s", (order) => {
    it.each([
      {
        name: "replacement",
        start: "n",
        keys: ["i", "\x7f", "o"],
        partial: ["i", "\b", " ", "\b"],
        end: "o",
        names: ["notes.md"],
        suffix: "tes.md ",
      },
      {
        name: "zsh renders only the final edit",
        start: "n",
        keys: ["ox", "\x7f"],
        partial: [],
        end: "o",
        names: ["notes.md"],
        suffix: "tes.md ",
      },
      {
        name: "zsh folds an edit back to the original line",
        start: "no",
        keys: ["x", "\x7f"],
        partial: ["\x1b]2;waiting\x07"],
        end: "",
        names: ["notes.md"],
        suffix: "tes.md ",
      },
      {
        name: "zsh final edit has the wrong letter",
        start: "n",
        keys: ["ox", "\x7f"],
        partial: [],
        end: "i",
        names: [],
        suffix: "",
      },
      {
        name: "zsh redraw leaves the original line untouched",
        start: "n",
        keys: ["ox", "\x7f"],
        partial: [],
        end: "\x1b]2;still waiting\x07",
        names: [],
        suffix: "",
      },
      {
        name: "coalesced erase to end of line",
        start: "n",
        keys: ["ox", "\x7f"],
        partial: [],
        end: "ox\b\x1b[K",
        names: ["notes.md"],
        suffix: "tes.md ",
      },
      {
        name: "coalesced erase of an explicit space",
        start: "n",
        keys: ["o ", "\x7f"],
        partial: ["o", "\x1b[K"],
        end: " \b\x1b[K",
        names: ["notes.md"],
        suffix: "tes.md ",
      },
      {
        name: "erase a pending double-width character",
        start: "n",
        keys: ["o界", "\x7f"],
        partial: [],
        end: "o界\b\b  \b\b",
        names: ["notes.md"],
        suffix: "tes.md ",
      },
      {
        name: "fragment before erase to end of line",
        start: "n",
        keys: ["ox", "\x7f"],
        partial: ["o", "\x1b[K", "x", "\b"],
        end: "\x1b[0K",
        names: ["notes.md"],
        suffix: "tes.md ",
      },
      {
        name: "erase a double-width character",
        start: "no界",
        keys: ["\x7f"],
        partial: ["\b\b", "  ", "\b"],
        end: "\b",
        names: ["notes.md"],
        suffix: "tes.md ",
      },
      {
        name: "two corrections before echo",
        start: "n",
        keys: ["otxx", "\x7f", "\x7f"],
        partial: ["otxx", "\b \b", "\b", " "],
        end: "\b",
        names: ["notes.md"],
        suffix: "es.md ",
      },
      {
        name: "split erase",
        start: "no",
        keys: ["\x7f"],
        partial: ["\b", " "],
        end: "\b",
        names: ["nine.md", "notes.md"],
        suffix: "ine.md ",
      },
      {
        name: "nested folder",
        start: "n",
        keys: ["ested/no"],
        partial: ["ested/"],
        end: "no",
        names: ["nested/notes.md"],
        suffix: "tes.md ",
      },
      {
        name: "shortcut during nested path echo",
        start: "n",
        keys: ["ested/no"],
        beforeShortcut: "ested/n",
        partial: ["\x1b]2;waiting\x07"],
        end: "o",
        names: ["nested/notes.md"],
        suffix: "tes.md ",
      },
      {
        name: "shortcut during erase",
        start: "no",
        keys: ["\x7f"],
        beforeShortcut: "\b",
        partial: [" "],
        end: "\b",
        names: ["nine.md", "notes.md"],
        suffix: "ine.md ",
      },
      {
        name: "new key during erase",
        start: "no",
        keys: ["\x7f"],
        beforeShortcut: "\b",
        extraKey: "i",
        partial: [" ", "\b"],
        end: "i",
        names: ["nine.md"],
        suffix: "ne.md ",
      },
    ])("waits for the full SSH redraw before offering the latest path ($name)", async (example) => {
      const held = deferred();
      const nested = example.names[0]?.startsWith("nested/");
      const list = vi.fn<PathSource["list"]>(async (_project, folder) => {
        if (folder === "src/nested")
          return {
            entries: [
              { rawName: "nine.md", kind: "file" },
              { rawName: "notes.md", kind: "file" },
            ],
          };
        await held.promise;
        if (nested) return { entries: [{ rawName: "not-in-nested.md", kind: "file" }] };
        return {
          entries: [
            { rawName: "nine.md", kind: "file" },
            { rawName: "notes.md", kind: "file" },
          ],
        };
      });
      const { sessions, controller } = setup({
        spec: sshTo("db.example"),
        paths: { current: () => ({ project: "db", host: "db.example", root: "/work" }), list },
      });
      await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      const show = async (text: string) => {
        sessions.events.onOutput(new TextEncoder().encode(text));
        await new Promise<void>((done) => controller.terminal.write("", done));
      };
      await show(
        "\x1b]133;A\x07\x1b]7;file://db.example/work/src\x07$ \x1b]133;B\x07cat " + example.start,
      );
      const stale = controller.complete();
      await vi.waitFor(() => expect(list).toHaveBeenCalledOnce());
      for (const key of example.keys) controller.type(key);
      await expect.poll(() => writtenTo(sessions)).toBe(example.keys.join(""));
      if (example.beforeShortcut) await show(example.beforeShortcut);
      if (example.extraKey) controller.type(example.extraKey);
      const typedKeys = example.keys.join("") + (example.extraKey ?? "");
      await expect.poll(() => writtenTo(sessions)).toBe(typedKeys);
      let finished = false;
      const latest = controller.complete().then((opened) => {
        finished = true;
        return opened;
      });
      if (order === "listing first") {
        held.resolve();
        await stale;
      }
      for (const intermediate of example.partial) {
        // oxlint-disable-next-line no-await-in-loop -- observe each paint before delivering the next SSH chunk.
        await show(intermediate);
        expect(controller.getCompletion()).toBeUndefined();
        expect(finished).toBe(false);
      }
      await show(example.end);
      if (order === "echo first") held.resolve();
      expect(await stale).toBe(false);
      expect(await latest).toBe(example.names.length > 0);
      expect(controller.getCompletion()?.items.map((item) => item.name) ?? []).toEqual(
        example.names,
      );
      const folders = nested ? ["src", "src/nested"] : ["src"];
      expect(list.mock.calls.map(([, folder]) => folder)).toEqual(folders);
      controller.acceptCompletion();
      await expect.poll(() => writtenTo(sessions)).toBe(typedKeys + example.suffix);
    });
  });

  it("discards a pending directory's entries when another marked prompt claims the same path", async () => {
    const held = deferred();
    const list = vi.fn<PathSource["list"]>(async () => ({
      entries: [{ rawName: "new-file", kind: "file" }],
    }));
    list.mockImplementationOnce(async () => {
      await held.promise;
      return { entries: [{ rawName: "no-longer-there", kind: "file" }] };
    });
    const { sessions, controller } = setup({
      spec: sshTo("db.example"),
      paths: { current: () => ({ project: "db", root: "/work", host: "db.example" }), list },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const show = async (s: string) => {
      sessions.events.onOutput(new TextEncoder().encode(s));
      await new Promise<void>((done) => controller.terminal.write("", done));
    };
    const prompt = "\x1b]133;A\x07\x1b]7;file://db.example/work\x07$ \x1b]133;B\x07cat n";
    await show(prompt);
    const first = controller.complete();
    await vi.waitFor(() => expect(list).toHaveBeenCalledOnce());
    await show("\r\n\x1b]133;C\x07\x1b]133;D;0\x07" + prompt);
    const next = controller.complete();
    held.resolve();
    expect(await first).toBe(false);
    expect(await next).toBe(true);
    expect(controller.getCompletion()?.items.map((candidate) => candidate.name)).toEqual([
      "new-file",
    ]);
    controller.acceptCompletion();
    await expect.poll(() => writtenTo(sessions)).toBe("ew-file ");
  });

  it("drops a pending SFTP listing on a target change and keeps static options on a listing failure", async () => {
    const waiting = deferred();
    let scope = { project: "original", host: "db.example", root: "/work" };
    const list = vi.fn<PathSource["list"]>(async () => {
      await waiting.promise;
      return { entries: [{ rawName: "notes", kind: "file" }] };
    });
    const { sessions, controller } = setup({
      spec: sshTo("db.example"),
      paths: { current: () => scope, list },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const show = async (raw: string) => {
      sessions.events.onOutput(new TextEncoder().encode(raw));
      await new Promise<void>((done) => controller.terminal.write("", done));
    };
    const prompt = "\x1b]133;A\x07\x1b]7;file://db.example/work\x07$ \x1b]133;B\x07";
    await show(prompt + "cat no");
    await settledSize(controller);
    const opening = controller.complete();
    await vi.waitFor(() => expect(list).toHaveBeenCalledOnce());
    scope = { ...scope, project: "replacement" };
    waiting.resolve();
    expect(await opening).toBe(false);
    expect(await controller.complete()).toBe(true);
    scope = { ...scope, root: "/different" };
    controller.acceptCompletion();
    expect(writtenTo(sessions)).toBe("");
    scope = { ...scope, root: "/work" };
    list.mockRejectedValueOnce(new Error("link closed"));
    await show("\r\n" + prompt + "git checkou");
    expect(await controller.complete()).toBe(true);
    expect(controller.getCompletion()?.items.map((item) => item.name)).toEqual(["checkout"]);
  });

  it("offers what may follow at a marked prompt, and types the rest without Enter", async () => {
    const { sessions, controller, show } = await marked();
    await show("git checkou");
    expect(await controller.complete()).toBe(true);
    const open = controller.getCompletion();
    expect(open?.current).toBe("checkou");
    const names = open?.items.map((item) => item.name) ?? [];
    expect(names).toContain("checkout");
    controller.acceptCompletion(names.indexOf("checkout"));
    expect(controller.getCompletion()).toBeUndefined();
    await expect.poll(() => writtenTo(sessions)).toBe("t ");
  });

  it("takes only its own keys while open, and lets any other through", async () => {
    const { sessions, controller, show } = await marked();
    controller.focus();
    await show("systemctl re");
    expect(await controller.complete()).toBe(true);
    await userEvent.keyboard("{ArrowDown}");
    expect(controller.getCompletion()?.selected).toBe(1);
    await userEvent.keyboard("{Escape}");
    expect(controller.getCompletion()).toBeUndefined();
    expect(writtenTo(sessions)).toBe("");
    expect(await controller.complete()).toBe(true);
    await userEvent.keyboard("x");
    expect(controller.getCompletion()).toBeUndefined();
    await expect.poll(() => writtenTo(sessions)).toBe("x");
    // Tab takes the selection, and no tab reaches the shell.
    await show("\r\u001b]133;A\u0007$ \u001b]133;B\u0007systemctl resta");
    expect(await controller.complete()).toBe(true);
    await userEvent.keyboard("{Tab}");
    await expect.poll(() => writtenTo(sessions)).toBe("xrt ");
  });

  it("types the rest in linked panes too, as the word's start went there", async () => {
    const { sessions, controller, show } = await marked();
    const heard: string[] = [];
    controller.setInputListener((data) => heard.push(data));
    await show("git checkou");
    expect(await controller.complete()).toBe(true);
    controller.acceptCompletion(0);
    await expect.poll(() => writtenTo(sessions)).toBe("t ");
    expect(heard).toEqual(["t "]);
  });

  it("reads the line again when its echo lands while a spec loads", async () => {
    const { controller, show } = await marked();
    await show("helm ins");
    const opening = controller.complete();
    await show("t");
    expect(await opening).toBe(true);
    expect(controller.getCompletion()?.current).toBe("inst");
  });

  it("lets Enter through to the shell once the list no longer fits the line", async () => {
    const { sessions, controller, show } = await marked();
    controller.focus();
    await show("git checkou");
    expect(await controller.complete()).toBe(true);
    await show("\r\n\u001b]133;A\u0007$ \u001b]133;B\u0007git status");
    await userEvent.keyboard("{Enter}");
    expect(controller.getCompletion()).toBeUndefined();
    await expect.poll(() => writtenTo(sessions)).toBe("\r");
  });

  it("does not start a line at a continuation prompt", async () => {
    const { controller, show } = await marked();
    controller.type("git \\\r");
    await show("git \\\r\n\u001b]133;A;k=s\u0007> \u001b]133;B\u0007ch");
    expect(await controller.complete()).toBe(false);
  });

  it("takes nothing once the host has redrawn the line", async () => {
    const { sessions, controller, show } = await marked();
    await show("git checkou");
    expect(await controller.complete()).toBe(true);
    await show("\r\n\u001b]133;A\u0007$ \u001b]133;B\u0007");
    controller.acceptCompletion(0);
    expect(writtenTo(sessions)).toBe("");
  });

  it("is not at the prompt after Enter, for a shell that sends no C mark", async () => {
    const { controller, show } = await marked();
    expect(controller.canInsertCommand).toBe(true);
    controller.type("mysql\r");
    expect(controller.canInsertCommand).toBe(false);
    await show("mysql\r\nmysql> ");
    expect(await controller.complete()).toBe(false);
    await show("\u001b]133;A\u0007$ \u001b]133;B\u0007");
    expect(controller.canInsertCommand).toBe(true);
  });

  it("takes a B mark only after a prompt's A", async () => {
    const { controller, show } = await marked();
    controller.type("tail -f log\r");
    await show("tail -f log\r\n\u001b]133;C\u0007");
    // A followed log prints a B of its own.
    await show("planted \u001b]133;B\u0007git checkou");
    expect(controller.canInsertCommand).toBe(false);
    expect(await controller.complete()).toBe(false);
  });

  it("offers nothing where it would guess", async () => {
    const { controller, show } = await marked();
    // Text after the cursor.
    await show("git checkou\u001b[2D");
    expect(await controller.complete()).toBe(false);
    // A command running: past the C mark.
    await show("\u001b[2C\r\n\u001b]133;C\u0007");
    expect(await controller.complete()).toBe(false);
    expect(controller.canInsertCommand).toBe(false);
    // A password prompt at a new prompt's place.
    await show("\u001b]133;A\u0007$ \u001b]133;B\u0007");
    await show("\r\n[sudo] password for ops: ");
    expect(await controller.complete()).toBe(false);
    // A shell that marks nothing.
    const plain = await running("db.example");
    plain.sessions.events.onOutput(new TextEncoder().encode("$ git checkou"));
    await new Promise<void>((resolve) => plain.controller.terminal.write("", resolve));
    expect(await plain.controller.complete()).toBe(false);
  });
});

/** A host link status as the backend streams it. */
function linkStatus(
  connection: ConnectionView,
  runtime: HostRuntimeView = { kind: "unchecked" },
  freshness: FreshnessView = { kind: "cached", atMs: Date.now() },
): LinkView {
  return {
    kind: "status",
    connection,
    runtime,
    freshness,
    runtimes: [],
    survivesLogout: "unknown",
    survivesReboot: "unknown",
  };
}

describe("saved panes with a host link", () => {
  const SSH: SessionSpec = {
    kind: "host",
    hostId: "db",
    label: "Database",
    target: { destination: { user: "ops", host: "db", port: 22 }, route: { kind: "direct" } },
  };
  const TMUX: SessionSpec = {
    kind: "runtime",
    hostId: "db",
    label: "Database",
    key: { instance: "tmux:1:2", runtimeId: "$0" },
    witness: 3,
    control: 1,
    window: 1,
    pane: 1,
  };

  it.each([SSH, TMUX])(
    "keeps lost $kind panes cached without reopening or replaying input",
    async (spec) => {
      let publish: ((value: LinkView) => void) | undefined;
      const unsubscribe = vi.fn<() => void>();
      const reconnect = vi.fn<HostLinkClient["reconnect"]>(async () => {});
      const cancel = vi.fn<HostLinkClient["cancel"]>(async () => {});
      const hostLinks: HostLinkClient = {
        subscribe(_id, status) {
          publish = status;
          return unsubscribe;
        },
        reconnect,
        cancel,
        async disable() {},
      };
      const { sessions, controller } = setup({ spec, hostLinks });
      const view = await mount(controller);
      sessions.resolveOpen();
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      controller.type("before\r");
      await vi.waitFor(() => expect(sessions.session.write).toHaveBeenCalledWith("before\r"));
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
      try {
        sessions.events.onExit(null, true);
        await vi.advanceTimersByTimeAsync(120_000);
      } finally {
        vi.useRealTimers();
      }
      publish?.(
        linkStatus({
          kind: "reconnecting",
          attempt: 1,
          retryAtMs: Date.now() + 1000,
          reason: "The SSH link stopped answering",
          class: "timeout",
        }),
      );
      await expect.element(view.getByTestId("cached-terminal")).toBeVisible();
      await expect
        .element(view.getByText("Input is locked until the host reconnects", { exact: false }))
        .toBeVisible();
      controller.type("while lost\r");
      controller.stopReconnecting();
      expect(cancel).toHaveBeenCalledWith("db");
      controller.reconnectNow();
      expect(reconnect).toHaveBeenCalledWith("db", expect.any(Function));
      // Connected, but the host's state is unreadable: the connection stays
      // and the runtime axis says why.
      publish?.(
        linkStatus(
          { kind: "connected" },
          { kind: "checkFailed", reason: "Remote sessions could not be verified." },
        ),
      );
      await expect
        .element(
          view.getByText("Check failed: Remote sessions could not be verified.", { exact: false }),
        )
        .toBeVisible();
      publish?.(linkStatus({ kind: "connected" }));
      globalThis.dispatchEvent(new Event("online"));
      expect(sessions.opened).toHaveLength(1);
      expect(sessions.session.write.mock.calls).toEqual([["before\r"]]);
      expect(controller.status.kind).toBe("cached");
      controller.dispose();
      expect(unsubscribe).toHaveBeenCalledOnce();
    },
  );
});

/** A host link client whose status the test publishes. */
function linked() {
  let publish: ((value: LinkView) => void) | undefined;
  const hostLinks: HostLinkClient = {
    subscribe(_id, status) {
      publish = status;
      return () => {};
    },
    reconnect: async () => {},
    cancel: async () => {},
    async disable() {},
  };
  return { hostLinks, publish: (view: LinkView) => publish?.(view) };
}

/** What the session was sent, joined. */
function sent(sessions: FakeSessions): string {
  return sessions.session.write.mock.calls.map(([data]) => data).join("");
}

function bytesOf(value: string): Uint8Array {
  return new TextEncoder().encode(value);
}
/** The backend's mark that the session's first screen is complete. */
const DRAWN = new Uint8Array(0);
/** The rows on screen, as text. */
function viewportText(controller: TerminalController): string {
  const buffer = controller.terminal.buffer.active;
  return Array.from(
    { length: controller.terminal.rows },
    (_, row) => buffer.getLine(buffer.baseY + row)?.translateToString(true) ?? "",
  ).join("\n");
}

/** The rows above the screen, as text. */
function scrollbackText(controller: TerminalController): string {
  const buffer = controller.terminal.buffer.active;
  return Array.from(
    { length: buffer.baseY },
    (_, row) => buffer.getLine(row)?.translateToString(true) ?? "",
  ).join("\n");
}

/**
 * A full redraw of `lines` as tmux 3.4 writes it on attach (captured from
 * `tmux attach` on a 40x10 PTY): home, each row ended with EL and the next
 * reached with CR LF, the status line on the last row when there is one,
 * and the cursor put back at the end of the last line.
 */
function redraw(controller: TerminalController, lines: readonly string[], status?: string): string {
  const rows = controller.terminal.rows;
  const body = Array.from(
    { length: status === undefined ? rows : rows - 1 },
    (_, row) => `${lines[row] ?? ""}\u001b[K`,
  );
  if (status !== undefined) body.push(`\u001b[30m\u001b[42m${status}\u001b(B\u001b[m`);
  const cursor = `\u001b[${lines.length};${(lines.at(-1)?.length ?? 0) + 1}H`;
  return `\u001b[H${body.join("\r\n")}${cursor}`;
}

/**
 * Waits until the terminal's size held for a while: the bar under a cached
 * pane changes with its step, and the rows with it, which a redraw built
 * for the old size would not fit.
 */
async function settledSize(controller: TerminalController): Promise<void> {
  const size = () => `${controller.terminal.cols}x${controller.terminal.rows}`;
  await vi.waitFor(
    async () => {
      const before = size();
      await new Promise((resolve) => setTimeout(resolve, 100));
      expect(size()).toBe(before);
    },
    { timeout: 5000 },
  );
}

/** A few turns of the event loop and a frame, for output to be parsed. */
function parsed(): Promise<unknown> {
  return new Promise((resolve) => setTimeout(resolve, 100));
}

describe("a cached runtime pane on a host link", () => {
  const VERIFIED: SessionSpec = {
    kind: "runtime",
    hostId: "db",
    label: "Database",
    key: { instance: "tmux:1:2", runtimeId: "$0" },
    witness: 3,
  };
  const FRESH = linkStatus(
    { kind: "connected" },
    { kind: "running", version: null },
    { kind: "live", atMs: 1 },
  );

  async function cachedPane(
    screen?: string,
    timing: { markWaitMs?: number; checkRetryMs?: number } = {},
  ) {
    const links = linked();
    const { sessions, controller } = setup({
      spec: VERIFIED,
      hostLinks: links.hostLinks,
      ...timing,
    });
    const view = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    if (screen !== undefined) {
      sessions.events.onOutput(bytesOf(screen));
      await parsed();
    }
    sessions.events.onExit(null, true);
    await expect.element(view.getByTestId("cached-terminal")).toBeVisible();
    await view.getByTestId("terminal-host").click();
    return { links, sessions, controller, view };
  }

  it("bounds grid frames held before a cached pane reattaches", async () => {
    const { sessions, controller, links, view } = await cachedPane("cached top");
    links.publish(FRESH);
    const reconnect = sessions.events;
    for (let i = 0; i < 256; i++) reconnect.onGrid?.({ cols: i % 2 ? 80 : 120, rows: 40 });
    expect(controller.getScreenGap()).toBe(false);
    reconnect.onGrid?.({ cols: 100, rows: 40 });
    reconnect.onOutput(bytesOf("DISCARDED"));
    sessions.resolveOpen();
    await expect.element(view.getByText(/Screen out of sync/)).toBeVisible();
    expect(controller.sessionId).toBe(1);
    expect(controller.inputLocked).toBe(true);
    expect(viewportText(controller)).toContain("cached top");
    expect(viewportText(controller)).not.toContain("DISCARDED");
    expect(sessions.session.close).not.toHaveBeenCalled();
  });

  it("says when the screen was cached as Host tools does", async () => {
    const { controller, view } = await cachedPane();
    const { status } = controller;
    if (status.kind !== "cached") throw new Error("The pane is not cached");
    const bar = view.getByTestId("cached-terminal");
    await expect.element(bar).toBeVisible();
    expect(bar.element().textContent).toContain(
      `Cached at ${observedAt(status.since, Date.now())}. Input is locked`,
    );
  });

  /** A pane cached at 22:56 on 2026-12-13, its link reconnecting, on a frozen clock. */
  async function cachedLateAtNight() {
    const links = linked();
    const { sessions, controller } = setup({ spec: VERIFIED, hostLinks: links.hostLinks });
    const view = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    vi.setSystemTime(new Date(2026, 11, 13, 22, 56));
    sessions.events.onExit(null, true);
    const bar = view.getByTestId("cached-terminal");
    await vi.waitFor(() =>
      expect(bar.element().textContent).toContain("Cached at 22:56. Input is locked"),
    );
    // A link update keeps the pane cached, and its bar mounted.
    links.publish(
      linkStatus({
        kind: "reconnecting",
        attempt: 1,
        retryAtMs: Date.now() + 1000,
        reason: "The SSH link stopped answering",
        class: "timeout",
      }),
    );
    expect(controller.status.kind).toBe("cached");
    return { bar, mounted: bar.element() };
  }

  it("dates the Cached bar once a pane cached overnight passes midnight", async () => {
    try {
      const { bar, mounted } = await cachedLateAtNight();
      await vi.advanceTimersByTimeAsync(65 * 60_000);
      await vi.waitFor(() =>
        expect(bar.element().textContent).toContain("Cached at 2026-12-13 22:56. Input is locked"),
      );
      // The same bar, not a new mount.
      expect(bar.element()).toBe(mounted);
    } finally {
      vi.useRealTimers();
    }
  });

  it("dates the Cached bar when the window comes back on a later day", async () => {
    try {
      const { bar, mounted } = await cachedLateAtNight();
      // Asleep through midnight: the clock jumps while the timers wait.
      vi.setSystemTime(new Date(2026, 11, 14, 8, 5));
      globalThis.dispatchEvent(new Event("focus"));
      await vi.waitFor(() =>
        expect(bar.element().textContent).toContain("Cached at 2026-12-13 22:56. Input is locked"),
      );
      expect(bar.element()).toBe(mounted);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps the Cached bar and the lock through a greeting, and opens on the first screen's mark", async () => {
    const { links, sessions, controller, view } = await cachedPane();
    await userEvent.keyboard("a");

    // The link is back, its host state not read yet: the same verified
    // session attaches again by its key; the bar and the lock stay.
    links.publish(linkStatus({ kind: "connected" }, { kind: "unchecked" }, { kind: "neverRead" }));
    expect(sessions.opened).toHaveLength(2);
    expect(sessions.opened[1]?.spec).toEqual(VERIFIED);
    sessions.resolveOpen();
    // A greeting, then quiet: no screen is marked, so nothing opens, even
    // once the host's state is fresh.
    sessions.events.onOutput(bytesOf("Welcome to db\r\n"));
    links.publish(FRESH);
    await parsed();
    await userEvent.keyboard("b");
    expect(controller.status.kind).toBe("cached");
    await expect.element(view.getByTestId("cached-terminal")).toBeVisible();

    // The redraw and its mark: keys open once xterm applied it.
    sessions.events.onOutput(bytesOf("\u001b[H\u001b[2J$ "));
    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(controller.terminal.options.disableStdin).toBe(false);
    await expect.element(view.getByTestId("cached-terminal")).not.toBeInTheDocument();
    await userEvent.keyboard("c");
    await expect.poll(() => sent(sessions)).toBe("c");
  });

  it("opens on the mark however busy the output after it, with the host's inventory not read", async () => {
    const { links, sessions, controller } = await cachedPane();
    // Connected, and the host's state not read: the pane's own session is
    // what its screen waits for.
    links.publish(linkStatus({ kind: "connected" }, { kind: "unchecked" }, { kind: "neverRead" }));
    sessions.resolveOpen();
    sessions.events.onOutput(bytesOf("\u001b[H\u001b[2J$ top"));
    await parsed();
    expect(controller.status.kind).toBe("cached");
    sessions.events.onOutput(DRAWN);
    // A program that prints all the time, as top does.
    const busy = setInterval(() => sessions.events.onOutput(bytesOf("\u001b[Hload 0.42")), 10);
    try {
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      expect(controller.terminal.options.disableStdin).toBe(false);
      await userEvent.keyboard("{Control>}c{/Control}");
      await expect.poll(() => sent(sessions)).toBe("\u0003");
    } finally {
      clearInterval(busy);
    }
  });

  /**
   * The attach answers, its client marking a first screen or not, and tmux
   * taking screen checks for it or not.
   */
  const attachedAs = (
    sessions: FakeSessions,
    at: number,
    firstScreenMark: boolean,
    checkScreen?: () => Promise<void>,
  ) =>
    sessions.opened[at]?.events.runtime?.attached({
      key: VERIFIED.key,
      witness: VERIFIED.witness,
      path: "pty",
      firstScreenMark,
      ...(checkScreen ? { checkScreen } : {}),
    });

  it("refuses diff notes when an ordinary tmux client enables paste on its outer PTY", async () => {
    const pane = await cachedPane();
    pane.links.publish(FRESH);
    attachedAs(pane.sessions, 1, true);
    pane.sessions.resolveOpen();
    pane.sessions.events.onOutput(bytesOf("\u001b[?2004h"));
    await vi.waitFor(() => expect(pane.controller.terminal.modes.bracketedPasteMode).toBe(true));
    expect(pane.controller.agentPasteProblem(true)).toContain("cannot verify the agent pane");
    expect(pane.controller.agentPasteProblem(false)).toBe(
      "This tmux attachment cannot verify the agent pane’s paste mode. Choose another agent.",
    );
  });

  it("keeps ordinary multiline paste bracketed after an unverified control redraw", async () => {
    const { sessions, controller, links, view } = await cachedPane();
    links.publish(FRESH);
    sessions.events.runtime?.attached({
      key: VERIFIED.key,
      witness: VERIFIED.witness,
      path: "control",
      control: 1,
      windows: [],
      total: 1,
    });
    sessions.resolveOpen();
    sessions.events.onOutput(bytesOf("\x1b[?2004h"));
    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    await vi.waitFor(() => expect(controller.agentPasteProblem(true)).toBeUndefined());

    sessions.events.onOutput(bytesOf("\x1b[?1049l\x1b[r\x1b[H\x1b[2Jcaught up"));
    await vi.waitFor(() =>
      expect(controller.agentPasteProblem(true)).toContain("Could not verify"),
    );
    expect(controller.terminal.modes.bracketedPasteMode).toBe(true);
    controller.terminal.paste("first line\nsecond line");
    await view.getByRole("button", { name: "Paste", exact: true }).click();
    await vi.waitFor(() =>
      expect(sessions.session.write.mock.calls.map(([text]) => text).join("")).toBe(
        "\x1b[200~first line\rsecond line\x1b[201~",
      ),
    );
    sessions.events.onOutput(bytesOf("\x1b[?2004h"));
    await vi.waitFor(() => expect(controller.agentPasteProblem(true)).toBeUndefined());
    sessions.events.onOutput(bytesOf("\x1b[?2004l"));
    await vi.waitFor(() =>
      expect(controller.agentPasteProblem(true)).toContain("Could not verify"),
    );
  });

  /** A pane cached over "cached top", attached again by a client that marks no first screen. */
  const markerless = async () => {
    const pane = await cachedPane("cached top\r\n");
    pane.links.publish(FRESH);
    attachedAs(pane.sessions, 1, false);
    pane.sessions.resolveOpen();
    await vi.waitFor(() => expect(pane.controller.canShowLiveSession).toBe(true));
    return pane;
  };

  /** A running pane whose output lane runs its turns only when the test lets it. */
  const heldLane = async () => {
    const tasks: (() => void)[] = [];
    const output = new OutputScheduler({
      slice: 1024,
      direct: 1,
      turnMs: 1000,
      stallMs: 60_000,
      post: (task) => tasks.push(task),
      hidden: () => false,
    });
    const drain = async () => {
      for (let turn = 0; turn < 6; turn += 1) {
        while (tasks.length > 0) tasks.shift()?.();
        // oxlint-disable-next-line no-await-in-loop -- each turn waits for xterm
        await parsed();
      }
    };
    const links = linked();
    const { sessions, controller } = setup({ spec: VERIFIED, hostLinks: links.hostLinks, output });
    const view = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    return { drain, links, sessions, controller, view };
  };

  /**
   * The old stream's last output, `old`, still waits in the lane when it is
   * lost. The pane attaches again with a marked client, and the person
   * shows the live screen: the cached screen is to go aside.
   */
  const showLiveOver = async (old: string) => {
    const pane = await heldLane();
    const { links, sessions, controller, view } = pane;
    sessions.events.onOutput(bytesOf(old));
    sessions.events.onExit(null, true);
    await expect.element(view.getByTestId("cached-terminal")).toBeVisible();
    await view.getByTestId("terminal-host").click();
    links.publish(FRESH);
    attachedAs(sessions, 1, true);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.canShowLive).toBe(true));
    controller.showLive();
    await vi.waitFor(() => expect(sessions.opened).toHaveLength(3));
    attachedAs(sessions, 2, true);
    sessions.resolveOpen();
    await parsed();
    // The new attach's acknowledgement only switches a mode.
    sessions.events.onOutput(bytesOf("\u001b[?25l"));
    await parsed();
    return pane;
  };

  it("keeps the cached screen over an attach that marks no first screen, until the person shows the live session", async () => {
    const { sessions, controller, view } = await markerless();
    // Its acknowledgement, a clear, and the redraw after it, each in a batch
    // of its own: none of it is shown, and nothing opens.
    const batches = [
      "\u001b[?1049h\u001b[?25l",
      "\u001b[H\u001b[2J",
      redraw(controller, ["$ vim", "press a key"], "[0] 0:vim*"),
    ];
    for (const batch of batches) {
      sessions.events.onOutput(bytesOf(batch));
      // oxlint-disable-next-line no-await-in-loop -- each batch is checked on its own
      await parsed();
      expect(viewportText(controller)).toContain("cached top");
      expect(viewportText(controller)).not.toContain("press a key");
      expect(controller.status.kind).toBe("cached");
      // oxlint-disable-next-line no-await-in-loop -- each batch is checked on its own
      await userEvent.keyboard("a");
      expect(sent(sessions)).toBe("");
    }
    await expect.element(view.getByText(/never says when its screen is complete/u)).toBeVisible();
    expect(controller.canShowLive).toBe(false);
    await view.getByRole("button", { name: "Show live session" }).click();
    // The cached screen is gone, its scrollback too: the pane shows what the
    // attach wrote from its start, read only.
    await vi.waitFor(() => expect(viewportText(controller)).toContain("press a key"));
    expect(viewportText(controller)).not.toContain("cached top");
    expect(scrollbackText(controller)).not.toContain("cached top");
    expect(controller.status.kind).toBe("cached");
    await expect.element(view.getByText(/cannot verify a fresh screen/u)).toBeVisible();
    await expect.element(view.getByRole("button", { name: "Take input" })).not.toBeInTheDocument();
    await userEvent.keyboard("b");
    expect(sent(sessions)).toBe("");
  });

  it("keeps a markerless live screen read only, blank, drawn or updating", async () => {
    const { sessions, controller, view } = await markerless();
    // The client acknowledged and nothing else came: no output is held.
    await view.getByRole("button", { name: "Show live session" }).click();
    await vi.waitFor(() => expect(controller.liveSessionReadOnly).toBe(true));
    // The reset is applied and the screen is blank: read only, with nothing
    // that opens input.
    expect(viewportText(controller)).not.toContain("cached top");
    expect(controller.getLiveSession()).toBe("unmarked");
    await expect.element(view.getByText(/cannot verify a fresh screen/u)).toBeVisible();
    await expect.element(view.getByRole("button", { name: "Take input" })).not.toBeInTheDocument();
    const locked = async (key: string) => {
      await view.getByTestId("terminal-host").click();
      await userEvent.keyboard(key);
      await parsed();
      expect(sent(sessions)).toBe("");
      expect(controller.status.kind).toBe("cached");
      expect(controller.terminal.options.disableStdin).toBe(true);
    };
    await locked("{Control>}c{/Control}");
    // Herdr's acknowledgement (focus reporting on), a focus report and an
    // erase: still locked.
    sessions.events.onOutput(
      bytesOf("\u001b[?1049h\u001b[?1004h\u001b[I\u001b[O\u001b[H\u001b[2J"),
    );
    await parsed();
    await locked("{Control>}c{/Control}");
    // A full redraw, then quiet: nothing verifies it complete, so still
    // locked.
    sessions.events.onOutput(bytesOf(redraw(controller, ["top", "load 0"], "herdr")));
    await vi.waitFor(() => expect(viewportText(controller)).toContain("load 0"));
    await new Promise((resolve) => setTimeout(resolve, 300));
    await locked("a");
    // A monitor that keeps updating: still locked through the updates.
    let tick = 0;
    const updates = setInterval(() => {
      tick += 1;
      sessions.events.onOutput(bytesOf(`\u001b[2;1Hload ${tick}\u001b[K`));
    }, 20);
    try {
      await vi.waitFor(() => expect(tick).toBeGreaterThan(5));
      await locked("{Control>}c{/Control}");
      await expect
        .element(view.getByRole("button", { name: "Take input" }))
        .not.toBeInTheDocument();
    } finally {
      clearInterval(updates);
    }
  });

  it("keeps a markerless redraw held after the line feed into its last row locked, before and after its last bytes", async () => {
    const { sessions, controller, view } = await markerless();
    await view.getByRole("button", { name: "Show live session" }).click();
    await vi.waitFor(() => expect(controller.liveSessionReadOnly).toBe(true));
    await settledSize(controller);
    const full = redraw(controller, ["$ vim", "press a key"], "[0] 0:vim*");
    // A split PTY without Sync: the redraw stops right after the line feed
    // into its last row, the status line still to come.
    const held = full.lastIndexOf("\r\n") + 2;
    sessions.events.onOutput(bytesOf(full.slice(0, held)));
    await vi.waitFor(() => expect(viewportText(controller)).toContain("press a key"));
    expect(controller.terminal.buffer.active.cursorY).toBe(controller.terminal.rows - 1);
    // The person tries to take input during the pause: there is nothing to
    // take it with, and Ctrl+C and keys reach nothing.
    await new Promise((resolve) => setTimeout(resolve, 500));
    await expect.element(view.getByRole("button", { name: "Take input" })).not.toBeInTheDocument();
    await view.getByTestId("terminal-host").click();
    await userEvent.keyboard("{Control>}c{/Control}a");
    await parsed();
    expect(sent(sessions)).toBe("");
    expect(controller.status.kind).toBe("cached");
    expect(controller.terminal.options.disableStdin).toBe(true);
    // The status line comes: the screen is complete, and nothing says so,
    // so the pane stays read only.
    sessions.events.onOutput(bytesOf(full.slice(held)));
    await vi.waitFor(() => expect(viewportText(controller)).toContain("[0] 0:vim*"));
    await new Promise((resolve) => setTimeout(resolve, 300));
    await userEvent.keyboard("{Control>}c{/Control}b");
    await parsed();
    expect(sent(sessions)).toBe("");
    expect(controller.status.kind).toBe("cached");
    expect(controller.terminal.options.disableStdin).toBe(true);
  });

  it("keeps Ctrl+C locked while a Herdr redraw tail is delayed past an observer's blank paint", async () => {
    const { links, sessions, controller, view } = await cachedPane("cached top\r\n");
    links.publish(FRESH);
    const readScreen = vi.fn<() => Promise<HerdrScreen>>(async () => ({
      cols: controller.terminal.cols,
      rows: controller.terminal.rows,
      paint: bytesOf("\u0018\u001b[H\u001b[2J\u001b[?9001l"),
    }));
    sessions.opened[1]?.events.runtime?.attached({
      key: VERIFIED.key,
      witness: VERIFIED.witness,
      path: "pty",
      firstScreenMark: true,
      readScreen,
    });
    sessions.resolveOpen();
    sessions.events.onOutput(bytesOf("\u0018\u001b[H\u001b[2Jprefix"));
    await vi.waitFor(() => expect(viewportText(controller)).toContain("prefix"));
    await view.getByTestId("terminal-host").click();
    await userEvent.keyboard("{Control>}c{/Control}a");
    expect(sent(sessions)).toBe("");
    expect(controller.awaitingFreshScreen).toBe(true);
    expect(readScreen).not.toHaveBeenCalled();
    sessions.events.onOutput(bytesOf("\u001b[H\u001b[2J"));
    await parsed();
    expect(controller.awaitingFreshScreen).toBe(true);
    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.awaitingFreshScreen).toBe(false));
    await userEvent.keyboard("{Control>}c{/Control}b");
    await expect.poll(() => sent(sessions)).toBe("\u0003b");
    expect(sessions.opened).toHaveLength(2);
  });

  it("opens a Herdr redraw followed by another update within the same xterm write", async () => {
    const { links, sessions, controller, view, drain } = await heldLane();
    sessions.events.onExit(null, true);
    await expect.element(view.getByTestId("cached-terminal")).toBeVisible();
    links.publish(FRESH);
    attachedAs(sessions, 1, true);
    sessions.resolveOpen();
    sessions.events.onOutput(bytesOf("\u0018\u001b[H\u001b[2Jfirst"));
    sessions.events.onOutput(DRAWN);
    sessions.events.onOutput(bytesOf("\u001b[H\u001b[2Jsecond"));
    expect(controller.awaitingFreshScreen).toBe(true);
    await drain();
    await vi.waitFor(() => expect(controller.awaitingFreshScreen).toBe(false));
    expect(viewportText(controller)).toContain("second");
    await view.getByTestId("terminal-host").click();
    await userEvent.keyboard("x");
    await expect.poll(() => sent(sessions)).toBe("x");
  });

  it("discards the cached screen only after the old stream's queued output", async () => {
    const { drain, links, sessions, controller, view } = await heldLane();
    sessions.events.onOutput(bytesOf("old text\r\n"));
    sessions.events.onExit(null, true);
    await expect.element(view.getByTestId("cached-terminal")).toBeVisible();
    links.publish(FRESH);
    attachedAs(sessions, 1, false);
    sessions.resolveOpen();
    sessions.events.onOutput(bytesOf("$ "));
    await vi.waitFor(() => expect(controller.canShowLiveSession).toBe(true));
    controller.showLiveSession();
    await parsed();
    // The reset waits for the old output still in the lane.
    expect(controller.liveSessionReadOnly).toBe(false);
    await drain();
    await vi.waitFor(() => expect(controller.liveSessionReadOnly).toBe(true));
    await drain();
    expect(viewportText(controller)).not.toContain("old text");
    expect(scrollbackText(controller)).not.toContain("old text");
    expect(viewportText(controller)).toContain("$");
    // Still read only: the person takes input.
    expect(controller.status.kind).toBe("cached");
    expect(controller.terminal.options.disableStdin).toBe(true);
  });

  it("sets the cached screen aside only after the old stream's queued output, and says so only then", async () => {
    const { drain, sessions, controller, view } = await showLiveOver("old text\r\n");
    // The reset waits for the old output: the old screen still shows, and
    // the bar keeps its cached time.
    expect(viewportText(controller)).toContain("connection lost");
    expect(controller.liveReadOnly).toBe(false);
    await expect.element(view.getByText(/^Cached at /u)).toBeVisible();
    await expect
      .element(view.getByText(/the screen above is the session/u))
      .not.toBeInTheDocument();
    await drain();
    // The old output went with the cached screen, after it was parsed.
    expect(scrollbackText(controller)).toContain("old text");
    expect(viewportText(controller)).not.toContain("old text");
    expect(controller.status.kind).toBe("cached");
    // Only now does the bar say the screen is the session's own.
    expect(controller.liveReadOnly).toBe(true);
    await expect.element(view.getByText(/the screen above is the session/u)).toBeVisible();
    await view.getByTestId("terminal-host").click();
    await userEvent.keyboard("a");
    expect(sent(sessions)).toBe("");
  });

  it.each([
    ["on the normal screen", "old text\r\n\u001b[1;5r"],
    ["on the alternate screen", "\u001b[?1049h\u001b[Hold text\r\n\u001b[1;5r"],
  ])(
    "sets the cached screen aside after old output that set scroll margins %s",
    async (_where, old) => {
      const { drain, sessions, controller, view } = await showLiveOver(old);
      await drain();
      expect(controller.terminal.buffer.active.type).toBe("normal");
      expect(viewportText(controller)).not.toContain("old text");
      expect(viewportText(controller)).not.toContain("connection lost");
      expect(controller.status.kind).toBe("cached");
      await view.getByTestId("terminal-host").click();
      await userEvent.keyboard("a");
      expect(sent(sessions)).toBe("");
    },
  );

  it("keeps the lock through a scrollback clear and a bare screen clear, until the redraw's mark", async () => {
    const { links, sessions, controller } = await cachedPane("cached top\r\n");
    links.publish(FRESH);
    sessions.opened[1]?.events.runtime?.attached({
      key: VERIFIED.key,
      witness: VERIFIED.witness,
      path: "pty",
      firstScreenMark: true,
    });
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.canShowLive).toBe(true));
    // A login message with a scrollback clear, then a batch that only
    // clears the screen: neither is the redraw's end.
    sessions.events.onOutput(bytesOf("Last login: today\r\n\u001b[3J"));
    await parsed();
    expect(controller.status.kind).toBe("cached");
    sessions.events.onOutput(bytesOf("\u001b[?1049h\u001b[H\u001b[2J"));
    await parsed();
    expect(controller.status.kind).toBe("cached");
    await userEvent.keyboard("a");
    expect(sent(sessions)).toBe("");
    // The redraw comes later, and its mark opens input.
    sessions.events.onOutput(bytesOf("$ "));
    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    await userEvent.keyboard("b");
    await expect.poll(() => sent(sessions)).toBe("b");
  });

  it("attaches again with the cached screen aside, and opens on the new attach's mark", async () => {
    const { links, sessions, controller, view } = await cachedPane("cached top\r\n");
    links.publish(FRESH);
    sessions.opened[1]?.events.runtime?.attached({
      key: VERIFIED.key,
      witness: VERIFIED.witness,
      path: "pty",
      firstScreenMark: true,
    });
    sessions.resolveOpen();
    // tmux set not to write synchronized output: the redraw comes without
    // its end, and nothing opens by itself. What came so far is drawn
    // over the cached screen, which still shows.
    sessions.events.onOutput(bytesOf("partial "));
    await parsed();
    expect(controller.status.kind).toBe("cached");
    await userEvent.keyboard("a");
    expect(sent(sessions)).toBe("");
    await expect
      .element(view.getByText(/If that does not come, show the live screen/u))
      .toBeVisible();
    await view.getByRole("button", { name: "Show live screen" }).click();
    await vi.waitFor(() => expect(sessions.opened).toHaveLength(3));
    expect(sessions.session.close).toHaveBeenCalled();
    expect(sessions.opened[2]?.spec).toEqual(VERIFIED);
    sessions.opened[2]?.events.runtime?.attached({
      key: VERIFIED.key,
      witness: VERIFIED.witness,
      path: "pty",
      firstScreenMark: true,
    });
    sessions.resolveOpen();
    await parsed();
    // The cached screen is in the scrollback; the acknowledgement alone
    // opens nothing.
    expect(scrollbackText(controller)).toContain("cached top");
    expect(viewportText(controller)).not.toContain("cached top");
    expect(controller.status.kind).toBe("cached");
    expect(controller.liveReadOnly).toBe(true);
    await expect
      .element(view.getByText(/read only until the session says it is complete/u))
      .toBeVisible();
    await userEvent.keyboard("a");
    expect(sent(sessions)).toBe("");
    sessions.events.onOutput(bytesOf("live$ "));
    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(viewportText(controller)).toContain("live$");
    await userEvent.keyboard("b");
    await expect.poll(() => sent(sessions)).toBe("b");
  });

  /**
   * A pane cached over "cached top", attached again by a marked client whose
   * mark never comes (terminal-overrides took `Sync` away), shown live with
   * Show live screen, its mark awaited for `markWaitMs`.
   */
  const markedLive = async (markWaitMs: number) => {
    const pane = await cachedPane("cached top\r\n", { markWaitMs });
    const { links, sessions, view } = pane;
    links.publish(FRESH);
    attachedAs(sessions, 1, true);
    sessions.resolveOpen();
    await view.getByRole("button", { name: "Show live screen" }).click();
    await vi.waitFor(() => expect(sessions.opened).toHaveLength(3));
    attachedAs(sessions, 2, true);
    sessions.resolveOpen();
    await parsed();
    return pane;
  };

  it("keeps a split tmux redraw without its mark locked, held or complete, and opens on the mark", async () => {
    const { sessions, controller, view } = await markedLive(1500);
    await settledSize(controller);
    // A window split in two panes, on tmux whose terminal-overrides took
    // `Sync` away: the redraw comes without its mark, held after the line
    // feed into its last row, the status line still to come.
    const full = `\u001b[?1049h${redraw(controller, ["left$  \u2502 right$", "       \u2502"], "[0] 0:sh*")}`;
    const held = full.lastIndexOf("\r\n") + 2;
    sessions.events.onOutput(bytesOf(full.slice(0, held)));
    await vi.waitFor(() => expect(viewportText(controller)).toContain("right$"));
    expect(controller.getLiveSession()).toBe("marking");
    await expect
      .element(view.getByText(/read only until the session says it is complete/u))
      .toBeVisible();
    // Past the bound the mark may never come: the bar says so, and there
    // is still nothing to take input with. Ctrl+C and keys reach nothing.
    await vi.waitFor(() => expect(controller.getLiveSession()).toBe("unmarked"), {
      timeout: 5000,
    });
    await expect.element(view.getByText(/cannot verify a fresh screen/u)).toBeVisible();
    await expect.element(view.getByRole("button", { name: "Take input" })).not.toBeInTheDocument();
    await view.getByTestId("terminal-host").click();
    await userEvent.keyboard("{Control>}c{/Control}a");
    await parsed();
    expect(sent(sessions)).toBe("");
    expect(controller.status.kind).toBe("cached");
    expect(controller.terminal.options.disableStdin).toBe(true);
    // The last bytes come, still without the mark: still locked.
    sessions.events.onOutput(bytesOf(full.slice(held)));
    await vi.waitFor(() => expect(viewportText(controller)).toContain("[0] 0:sh*"));
    await new Promise((resolve) => setTimeout(resolve, 300));
    await userEvent.keyboard("{Control>}c{/Control}b");
    await parsed();
    expect(sent(sessions)).toBe("");
    expect(controller.status.kind).toBe("cached");
    // The mark comes after all: it verifies the screen, and input opens.
    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(controller.terminal.options.disableStdin).toBe(false);
    expect(sessions.opened).toHaveLength(3);
    await userEvent.keyboard("q");
    await expect.poll(() => sent(sessions)).toBe("q");
  });

  it("asks tmux to check a split redraw whose mark is overdue, keeps a partial one locked, and opens the same pane on the check's mark", async () => {
    const pane = await cachedPane("cached top\r\n", { markWaitMs: 300, checkRetryMs: 60_000 });
    const { links, sessions, controller, view } = pane;
    const check = vi.fn<() => Promise<void>>(async () => {});
    links.publish(FRESH);
    attachedAs(sessions, 1, true, check);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.canShowLive).toBe(true));
    // tmux's terminal-overrides took `Sync` away: no mark comes, and past
    // the bound tmux is asked to draw the screen again and mark it.
    expect(check).not.toHaveBeenCalled();
    await vi.waitFor(() => expect(check).toHaveBeenCalledOnce(), { timeout: 3000 });
    expect(controller.getLiveSession()).toBe("checking");
    await expect.element(view.getByText(/once it confirms the redraw is complete/u)).toBeVisible();
    await settledSize(controller);
    // A window split in two panes: the redraw comes held after the line
    // feed into its last row, the status line still to come.
    const full = `\u001b[?1049h${redraw(controller, ["left$  \u2502 right$", "       \u2502"], "[0] 0:sh*")}`;
    const held = full.lastIndexOf("\r\n") + 2;
    sessions.events.onOutput(bytesOf(full.slice(0, held)));
    await vi.waitFor(() => expect(viewportText(controller)).toContain("right$"));
    // The check's token has not come: Ctrl+C and keys reach nothing.
    await view.getByTestId("terminal-host").click();
    await userEvent.keyboard("{Control>}c{/Control}a");
    await parsed();
    expect(sent(sessions)).toBe("");
    expect(controller.status.kind).toBe("cached");
    expect(controller.terminal.options.disableStdin).toBe(true);
    // The redraw tmux was asked for, every row and the status line, still
    // without its mark: still locked.
    sessions.events.onOutput(bytesOf(full.slice(held)));
    sessions.events.onOutput(bytesOf(full));
    await vi.waitFor(() => expect(viewportText(controller)).toContain("[0] 0:sh*"));
    await new Promise((resolve) => setTimeout(resolve, 300));
    await userEvent.keyboard("{Control>}c{/Control}b");
    await parsed();
    expect(sent(sessions)).toBe("");
    expect(controller.status.kind).toBe("cached");
    // The host found the token after the redraw and marks it: the same pane
    // opens, on the same session, and a key reaches it.
    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(controller.terminal.options.disableStdin).toBe(false);
    expect(sessions.opened).toHaveLength(2);
    expect(viewportText(controller)).not.toContain("cached top");
    await userEvent.keyboard("q");
    await expect.poll(() => sent(sessions)).toBe("q");
    expect(check).toHaveBeenCalledOnce();
  });

  it("asks a client that marks no first screen for a check at once, and a token-like string the pane printed opens nothing", async () => {
    const pane = await cachedPane("cached top\r\n", { checkRetryMs: 60_000 });
    const { links, sessions, controller, view } = pane;
    // What the pane printed before the check was asked for, the check's
    // token among it: the host only strips the token it made for a request,
    // after that request, so these bytes stay output.
    const before =
      "\u001b]777;tauminus-start;0f1e2d3c4b5a69788796a5b4\u0007 3c4b5a69788796a5b4c3d2e1";
    const check = vi.fn<() => Promise<void>>(async () => {});
    links.publish(FRESH);
    sessions.events.onOutput(bytesOf(before));
    // tmux before 3.2: nothing marks its first screen, and tmux is asked
    // for a check as soon as the attach answers.
    attachedAs(sessions, 1, false, check);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(check).toHaveBeenCalledOnce());
    expect(controller.canShowLiveSession).toBe(false);
    expect(controller.getLiveSession()).toBe("checking");
    await expect.element(view.getByText(/once it confirms the redraw is complete/u)).toBeVisible();
    // The pane's output came before the request, and stays on the screen.
    await vi.waitFor(() => expect(viewportText(controller)).toContain("3c4b5a69788796a5b4c3d2e1"));
    sessions.events.onOutput(
      bytesOf(redraw(controller, ["$ vim", "3c4b5a69788796a5b4c3d2e1"], "[0]")),
    );
    await vi.waitFor(() => expect(viewportText(controller)).toContain("$ vim"));
    await new Promise((resolve) => setTimeout(resolve, 300));
    await view.getByTestId("terminal-host").click();
    await userEvent.keyboard("{Control>}c{/Control}a");
    await parsed();
    expect(sent(sessions)).toBe("");
    expect(controller.status.kind).toBe("cached");
    expect(controller.terminal.options.disableStdin).toBe(true);
    // Only the host's mark after the redraw opens input.
    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(sessions.opened).toHaveLength(2);
    await userEvent.keyboard("q");
    await expect.poll(() => sent(sessions)).toBe("q");
  });

  it("asks again when a check's mark does not come, and stops once the screen is fresh", async () => {
    const pane = await cachedPane("cached top\r\n", { checkRetryMs: 50 });
    const { links, sessions, controller } = pane;
    let calls = 0;
    const check = vi.fn<() => Promise<void>>(async () => {
      calls += 1;
      // The first request finds no live link; the next ones are taken, and
      // their marks are lost.
      if (calls === 1) throw new Error("The host is not connected.");
    });
    links.publish(FRESH);
    attachedAs(sessions, 1, false, check);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(check.mock.calls.length).toBeGreaterThanOrEqual(3));
    expect(controller.status.kind).toBe("cached");
    sessions.events.onOutput(bytesOf("$ "));
    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const asked = check.mock.calls.length;
    await new Promise((resolve) => setTimeout(resolve, 600));
    expect(check).toHaveBeenCalledTimes(asked);
  });

  it("asks for a check of the live screen only after the cached screen is aside", async () => {
    const pane = await cachedPane("cached top\r\n", { markWaitMs: 200, checkRetryMs: 60_000 });
    const { links, sessions, controller, view } = pane;
    const screens: string[] = [];
    const check = vi.fn<() => Promise<void>>(async () => {
      screens.push(viewportText(controller));
    });
    links.publish(FRESH);
    attachedAs(sessions, 1, true);
    sessions.resolveOpen();
    await view.getByRole("button", { name: "Show live screen" }).click();
    await vi.waitFor(() => expect(sessions.opened).toHaveLength(3));
    attachedAs(sessions, 2, true, check);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(check).toHaveBeenCalledOnce(), { timeout: 3000 });
    expect(screens[0]).not.toContain("cached top");
    expect(scrollbackText(controller)).toContain("cached top");
    expect(controller.getLiveSession()).toBe("checking");
    sessions.events.onOutput(bytesOf("live$ "));
    await parsed();
    await userEvent.keyboard("a");
    expect(sent(sessions)).toBe("");
    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(sessions.opened).toHaveLength(3);
    await userEvent.keyboard("b");
    await expect.poll(() => sent(sessions)).toBe("b");
  });

  it("keeps the live screen read only after Show live screen while its mark is awaited", async () => {
    const { links, sessions, controller, view } = await cachedPane("cached top\r\n");
    links.publish(FRESH);
    sessions.opened[1]?.events.runtime?.attached({
      key: VERIFIED.key,
      witness: VERIFIED.witness,
      path: "pty",
      firstScreenMark: true,
    });
    sessions.resolveOpen();
    await view.getByRole("button", { name: "Show live screen" }).click();
    await vi.waitFor(() => expect(sessions.opened).toHaveLength(3));
    sessions.opened[2]?.events.runtime?.attached({
      key: VERIFIED.key,
      witness: VERIFIED.witness,
      path: "pty",
      firstScreenMark: true,
    });
    sessions.resolveOpen();
    await parsed();
    sessions.events.onOutput(bytesOf("\u001b[?1049h\u001b[Hlive$ "));
    await parsed();
    expect(viewportText(controller)).toContain("live$");
    expect(viewportText(controller)).not.toContain("cached top");
    expect(controller.status.kind).toBe("cached");
    await expect.element(view.getByRole("button", { name: "Take input" })).not.toBeInTheDocument();
    await view.getByTestId("terminal-host").click();
    await userEvent.keyboard("a");
    expect(sent(sessions)).toBe("");
  });

  it("takes keys only after the attach resolves, when the screen came first", async () => {
    const { links, sessions, controller } = await cachedPane();
    links.publish(FRESH);
    expect(sessions.opened).toHaveLength(2);
    // The redraw and its mark arrive before the attach returns.
    sessions.events.onOutput(bytesOf("\u001b[H\u001b[2J$ "));
    sessions.events.onOutput(DRAWN);
    await parsed();
    await userEvent.keyboard("x");
    expect(controller.status.kind).toBe("cached");

    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(controller.terminal.options.disableStdin).toBe(false);
    await userEvent.keyboard("y");
    await expect.poll(() => sent(sessions)).toBe("y");
  });

  it("keeps a pane that took a cached one's place locked until its first screen's mark", async () => {
    const links = linked();
    const { sessions, controller } = setup({ spec: VERIFIED, hostLinks: links.hostLinks });
    controller.lockUntilFreshScreen();
    expect(controller.awaitingFreshScreen).toBe(true);
    const view = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    await view.getByTestId("terminal-host").click();
    links.publish(FRESH);
    sessions.events.onOutput(bytesOf("$ "));
    await parsed();
    await userEvent.keyboard("k");
    expect(controller.terminal.options.disableStdin).toBe(true);

    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.terminal.options.disableStdin).toBe(false));
    expect(controller.awaitingFreshScreen).toBe(false);
    await userEvent.keyboard("m");
    await expect.poll(() => sent(sessions)).toBe("m");
  });

  it("never reopens a plain shell in place", async () => {
    const links = linked();
    const spec: SessionSpec = {
      kind: "host",
      hostId: "db",
      label: "Database",
      target: { destination: { user: "ops", host: "db", port: 22 }, route: { kind: "direct" } },
    };
    const { sessions, controller } = setup({ spec, hostLinks: links.hostLinks });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    sessions.events.onExit(null, true);
    links.publish(FRESH);
    expect(sessions.opened).toHaveLength(1);
    expect(controller.status.kind).toBe("cached");
  });
});

describe("a Herdr session whose link comes back", () => {
  const HERDR: SessionSpec = {
    kind: "runtime",
    hostId: "db",
    label: "Database",
    key: { instance: "herdr:core", runtimeId: "t1" },
    witness: 1_700_000_000_123,
  };

  it("waits for the person's Rescan, since a Herdr command can start a stopped core", async () => {
    let publish: ((value: LinkView) => void) | undefined;
    const hostLinks: HostLinkClient = {
      subscribe(_id, status) {
        publish = status;
        return () => {};
      },
      reconnect: async () => {},
      cancel: async () => {},
      async disable() {},
    };
    const startHerdr = vi.fn<(ask: unknown) => Promise<void>>(async () => {});
    const { sessions, controller } = setup({ spec: HERDR, hostLinks, startHerdr });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
    try {
      sessions.events.onExit(null, true);
      await vi.advanceTimersByTimeAsync(120_000);
    } finally {
      vi.useRealTimers();
    }
    publish?.(
      linkStatus(
        {
          kind: "reconnecting",
          attempt: 1,
          retryAtMs: Date.now() + 1000,
          reason: "The SSH link stopped answering",
          class: "timeout",
        },
        { kind: "unchecked" },
        { kind: "neverRead" },
      ),
    );
    await vi.waitFor(() => expect(controller.status.kind).toBe("cached"));
    publish?.(linkStatus({ kind: "connected" }, { kind: "unchecked" }, { kind: "live", atMs: 1 }));
    await vi.waitFor(() =>
      expect(controller.status).toMatchObject({
        kind: "failed",
        waiting: true,
        afterLoss: true,
        message: "Waiting for you. Rescan or start the Herdr core on Database.",
      }),
    );
    // Nothing was opened again.
    expect(sessions.opened).toHaveLength(1);
    await controller.startHerdr?.();
    expect(startHerdr).toHaveBeenCalledOnce();
    expect(sessions.opened).toHaveLength(1);
    controller.rescanHerdr();
    await vi.waitFor(() => expect(sessions.opened).toHaveLength(2));
    expect(sessions.opened[1]?.spec).toMatchObject({ key: { runtimeId: "t1" }, waiting: false });
    // Herdr's acknowledgement comes before the attach answers: it is held.
    sessions.events.onOutput(bytesOf("\u001b[?1004h"));
    await parsed();
    expect(controller.terminal.options.disableStdin).toBe(true);
    sessions.opened[1]?.events.runtime?.attached({
      key: { instance: "herdr:core", runtimeId: "t1" },
      witness: HERDR.witness,
      path: "pty",
      firstScreenMark: true,
    });
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("cached"));
    sessions.events.onOutput(bytesOf("\u0018\u001b[H\u001b[2Jherdr> "));
    await vi.waitFor(() => expect(viewportText(controller)).toContain("herdr>"));
    expect(controller.terminal.options.disableStdin).toBe(true);
    await userEvent.keyboard("{Control>}c{/Control}");
    expect(sent(sessions)).toBe("");
    sessions.events.onOutput(DRAWN);
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(controller.terminal.options.disableStdin).toBe(false);
    expect(sessions.opened).toHaveLength(2);
  });

  it("takes its session and space from the record its attach verified", async () => {
    const specChanged = vi.fn<() => void>();
    const { sessions, controller } = setup({ spec: HERDR, specChanged });
    await mount(controller);
    expect(controller.spec).not.toHaveProperty("session");
    const attached = (herdr: { session: string; space?: string }) =>
      sessions.opened[0]?.events.runtime?.attached({
        key: { instance: "herdr:core", runtimeId: "t1" },
        witness: HERDR.witness,
        path: "pty",
        herdr,
        firstScreenMark: false,
      });
    attached({ session: "train", space: "s1" });
    expect(controller.spec).toMatchObject({ session: "train", space: "s1" });
    expect(specChanged).toHaveBeenCalledOnce();
    // The same names change nothing; a terminal out of its space loses it.
    attached({ session: "train", space: "s1" });
    expect(specChanged).toHaveBeenCalledOnce();
    attached({ session: "train" });
    expect(controller.spec).toMatchObject({ session: "train" });
    expect(controller.spec).not.toHaveProperty("space");
    controller.dispose();
  });
});

describe("TerminalController showing a tmux pane", () => {
  it("drops what xterm.js answers, but not a key that looks like an answer", async () => {
    const { sessions, controller } = setup({
      spec: {
        kind: "runtime",
        hostId: "db",
        label: "db",
        key: { instance: "tmux:1:2", runtimeId: "$0" },
        witness: 3,
        control: 1,
        window: 1,
        pane: 1,
      },
    });
    await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const written = () => sessions.session.write.mock.calls.map(([data]) => data).join("");
    // Device attributes: tmux answers its panes itself.
    controller.terminal.input("\u001b[?1;2c", false);
    // Shift+F3 sends what a cursor report would, and no query was made.
    controller.terminal.input("\u001b[1;2R", false);
    await expect.poll(written).toBe("\u001b[1;2R");
    // A program asks where the cursor is: xterm.js answers, and the
    // answer is tmux's to give.
    sessions.events.onOutput(new TextEncoder().encode("\u001b[6n"));
    await new Promise<void>((resolve) => controller.terminal.write("", resolve));
    controller.terminal.input("x", false);
    await expect.poll(written).toBe("\u001b[1;2Rx");
    // A query cut across two reads still counts.
    sessions.events.onOutput(new TextEncoder().encode("ok\u001b["));
    sessions.events.onOutput(new TextEncoder().encode("6n"));
    await new Promise<void>((resolve) => controller.terminal.write("", resolve));
    controller.terminal.input("y", false);
    await expect.poll(written).toBe("\u001b[1;2Rxy");
  });
});

describe("mostUrgent", () => {
  it("takes the most urgent of a tab's panes", () => {
    expect(mostUrgent([])).toBe("idle");
    expect(mostUrgent(["unread", "idle"])).toBe("unread");
    expect(mostUrgent(["unread", "error", "waiting"])).toBe("error");
    expect(mostUrgent(["waiting", "unread"])).toBe("waiting");
  });
});

function hub() {
  let send: ((event: ZmodemView) => void) | undefined;
  const client = {
    listen: vi.fn<ZmodemClient["listen"]>(async (handler) => {
      send = handler;
    }),
    receive: vi.fn<ZmodemClient["receive"]>(async () => {}),
    choose: vi.fn<ZmodemClient["choose"]>(async () => true),
    cancel: vi.fn<ZmodemClient["cancel"]>(async () => {}),
    reveal: vi.fn<ZmodemClient["reveal"]>(async () => {}),
  };
  const receive = new ZmodemHub(client);
  return { receive, client, send: (event: ZmodemView) => send?.(event) };
}

const banner = (screen: Awaited<ReturnType<typeof mount>>) =>
  screen.getByTestId("receive").query()?.textContent ?? "";

async function receiving() {
  const { receive, client, send } = hub();
  const { sessions, controller } = setup({ spec: sshTo("db"), zmodem: receive });
  const screen = await mount(controller);
  sessions.resolveOpen();
  await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
  return { sessions, controller, screen, client, send };
}

describe("files the host sends", () => {
  it("asks first, and sends the answer for this session only", async () => {
    const { controller, screen, client, send } = await receiving();
    send({ kind: "offered", session: 2, offer: 1, wants: "receive", protocol: "zmodem" });
    expect(controller.getZmodem()).toBeUndefined();
    send({ kind: "offered", session: 1, offer: 1, wants: "receive", protocol: "zmodem" });
    await expect.poll(() => banner(screen)).toContain("wants to send files");
    // A click as it appears was meant for what was there before.
    controller.answerZmodem(true);
    expect(client.receive).not.toHaveBeenCalled();
    await new Promise((resolve) => setTimeout(resolve, SETTLE));
    await screen.getByRole("button", { name: "Receive" }).click();
    expect(client.receive).toHaveBeenCalledWith(1, 1, true);
    // One answer per offer: a second click does nothing.
    await expect.element(screen.getByRole("button", { name: "Receive" })).toBeDisabled();
    controller.answerZmodem(true);
    expect(client.receive).toHaveBeenCalledTimes(1);
  });

  it("shows the accept bar beside the terminal grid, not in it, and sends nothing before an answer", async () => {
    const { sessions, controller, screen, client, send } = await receiving();
    send({ kind: "offered", session: 1, offer: 1, wants: "send", protocol: "trzsz" });
    await expect.poll(() => banner(screen)).toContain("waits for files (trz)");
    const bar = screen.getByTestId("receive").element();
    const grid = screen.getByTestId("terminal-host").element();
    expect(grid.contains(bar)).toBe(false);
    // Both are children of the pane's view.
    expect(bar.parentElement).toBe(grid.parentElement);
    expect(bar.getBoundingClientRect().top).toBeGreaterThanOrEqual(
      grid.getBoundingClientRect().bottom - 1,
    );
    // Nothing went to the backend or the host. An answer before the offer
    // has settled (SETTLE ms) is ignored, so this call is a no-op.
    controller.answerZmodem(true);
    expect(client.choose).not.toHaveBeenCalled();
    expect(client.receive).not.toHaveBeenCalled();
    expect(client.cancel).not.toHaveBeenCalled();
    expect(sessions.session.write).not.toHaveBeenCalled();
  });

  it("keeps keys from the host while files come, and Ctrl+C stops them", async () => {
    const { sessions, controller, screen, client, send } = await receiving();
    send({ kind: "offered", session: 1, offer: 1, wants: "receive", protocol: "zmodem" });
    send({ kind: "started", session: 1, folder: "/d" });
    send({ kind: "file", session: 1, name: "big.bin", size: 1_048_575 });
    send({ kind: "progress", session: 1, bytes: 1000, size: 1_048_575 });
    // Sizes read as the file panes show them, in powers of 1000.
    await expect.poll(() => banner(screen)).toContain("big.bin · 1.0 kB of 1.0 MB");
    controller.focus();
    await userEvent.keyboard("ls");
    controller.terminal.input("\u0003");
    expect(client.cancel).toHaveBeenCalledWith(1);
    send({ kind: "failed", session: 1, reason: "cancelled" });
    await expect.poll(() => banner(screen)).toContain("Transfer stopped: cancelled");
    expect(sessions.session.write).not.toHaveBeenCalled();
    // Keys go in again once it ended.
    await userEvent.keyboard("x");
    await vi.waitFor(() => expect(sessions.session.write).toHaveBeenCalledWith("x"));
  });

  it("names trzsz's tsz and trz in the offer", async () => {
    const { screen, send } = await receiving();
    send({ kind: "offered", session: 1, offer: 1, wants: "receive", protocol: "trzsz" });
    await expect.poll(() => banner(screen)).toContain("wants to send files (tsz)");
    send({ kind: "offered", session: 1, offer: 2, wants: "send", protocol: "trzsz" });
    await expect.poll(() => banner(screen)).toContain("waits for files (trz)");
  });

  it("lets the user choose files for rz, and says what went", async () => {
    const { controller, screen, client, send } = await receiving();
    send({ kind: "offered", session: 1, offer: 1, wants: "send", protocol: "zmodem" });
    await expect.poll(() => banner(screen)).toContain("waits for files (rz)");
    await new Promise((resolve) => setTimeout(resolve, SETTLE));
    await screen.getByRole("button", { name: "Choose files…" }).click();
    expect(client.choose).toHaveBeenCalledWith(1, 1);
    expect(client.receive).not.toHaveBeenCalled();
    send({ kind: "started", session: 1, folder: null });
    send({ kind: "file", session: 1, name: "notes.txt", size: 4096 });
    await expect.poll(() => banner(screen)).toContain("Sending notes.txt");
    send({
      kind: "finished",
      session: 1,
      folder: null,
      files: ["notes.txt"],
      moreFiles: 0,
      skipped: ["old.log"],
      moreSkipped: 0,
    });
    await expect.poll(() => banner(screen)).toContain("Sent notes.txt");
    await expect.poll(() => banner(screen)).toContain("the host skipped: old.log");
    await expect
      .element(screen.getByRole("button", { name: "Show folder" }))
      .not.toBeInTheDocument();
    controller.dismissZmodem();
  });

  it("says why an answer failed, and declines the offer", async () => {
    const { controller, screen, client, send } = await receiving();
    client.receive.mockRejectedValueOnce(new Error("could not open Downloads/Tauminus"));
    send({ kind: "offered", session: 1, offer: 1, wants: "receive", protocol: "zmodem" });
    await new Promise((resolve) => setTimeout(resolve, SETTLE));
    await screen.getByRole("button", { name: "Receive" }).click();
    await expect.poll(() => banner(screen)).toContain("could not open Downloads/Tauminus");
    expect(client.cancel).toHaveBeenCalledWith(1);
    await screen.getByRole("button", { name: "Close" }).click();
    await vi.waitFor(() => expect(controller.getZmodem()).toBeUndefined());
  });

  it("names what came and what was skipped, and a decline shows nothing", async () => {
    const { controller, screen, client, send } = await receiving();
    send({ kind: "offered", session: 1, offer: 1, wants: "receive", protocol: "zmodem" });
    await new Promise((resolve) => setTimeout(resolve, SETTLE));
    await screen.getByRole("button", { name: "Decline" }).click();
    expect(client.receive).toHaveBeenCalledWith(1, 1, false);
    send({ kind: "declined", session: 1 });
    await vi.waitFor(() => expect(controller.getZmodem()).toBeUndefined());
    send({ kind: "offered", session: 1, offer: 1, wants: "receive", protocol: "zmodem" });
    send({ kind: "started", session: 1, folder: "/d" });
    send({
      kind: "finished",
      session: 1,
      folder: "/d",
      files: ["a.txt"],
      moreFiles: 2,
      skipped: ["eviltxt.exe"],
      moreSkipped: 0,
    });
    await expect.poll(() => banner(screen)).toContain("Received a.txt and 2 more");
    await expect.poll(() => banner(screen)).toContain("skipped");
    await screen.getByRole("button", { name: "Show folder" }).click();
    expect(client.reveal).toHaveBeenCalled();
    await screen.getByRole("button", { name: "Close" }).click();
    await vi.waitFor(() => expect(controller.getZmodem()).toBeUndefined());
  });
});

describe("a command's full output", () => {
  const KEPT = { id: "a".repeat(32), bytes: 5, cut: false, kept: true };

  /** A Telnet pane whose recorder answers a numbered command with its kept output. */
  async function keeping(answer: typeof KEPT | null = KEPT) {
    const recorded: RecordedCommand[] = [];
    const watched: [number, GridSize][] = [];
    const opened: [string, string][] = [];
    const { sessions, controller } = setup({
      spec: { kind: "telnet", hostId: "box", label: "box" },
      beginRecord: () => (entry) => {
        recorded.push(entry);
        return Promise.resolve(entry.mark ? answer : null);
      },
      watchOutputs: (session, size) => watched.push([session, size]),
      openOutput: (output, title) => opened.push([output.id, title]),
    });
    const view = await mount(controller);
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    const show = (text: string) =>
      new Promise<void>((resolve) => {
        sessions.events.onOutput(new TextEncoder().encode(text));
        // Parsed once a write after it is.
        controller.terminal.write("", resolve);
      });
    /** A command the shell's marks number, typed and run. */
    const run = async (command: string, end: string) => {
      await show("\u001b]133;A\u0007$ \u001b]133;B\u0007");
      controller.type(`${command}\r`);
      await show(`${command}\r\n\u001b]133;C\u0007out\r\n\u001b]133;${end}\u0007`);
    };
    return { sessions, controller, view, recorded, watched, opened, show, run };
  }

  it("claims by the session's numbering, which a reopened view goes on with", async () => {
    const { sessions, controller, view, recorded, watched, opened, show, run } = await keeping();
    // Watched at the size the session opened at; resizes after it follow.
    expect(watched).toEqual([[1, sessions.opened[0]?.size]]);
    // A command the recorder never ran still takes a number.
    await show("\u001b]133;A\u0007\u001b]133;B\u0007\u001b]133;C\u0007\u001b]133;D;0\u0007");
    // The view goes and comes back; the session and its count stay.
    await view.unmount();
    await mount(controller);
    await run("make", "D;2");
    await show("\u001b]133;A\u0007$ ");
    expect(recorded.map((entry) => [entry.command, entry.mark])).toEqual([
      ["make", { ordinal: 2, exit: 2 }],
    ]);
    await vi.waitFor(() => expect(controller.copyTarget?.fullOutput).toEqual(KEPT));
    expect(controller.outputTarget?.id).toBe(controller.copyTarget?.id);
    controller.openBlockOutput(controller.copyTarget?.id ?? -1);
    expect(opened).toEqual([[KEPT.id, "make"]]);
  });

  it("counts a new session from its own first byte", async () => {
    const { sessions, controller, recorded, watched, show, run } = await keeping();
    await run("ls", "D;0");
    await show("\u001b]133;A\u0007$ ");
    sessions.events.onExit(null, true);
    await vi.waitFor(() => expect(controller.status.kind).toBe("failed"));
    controller.retry();
    sessions.resolveOpen();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    expect(watched).toHaveLength(2);
    await run("pwd", "D;0");
    await show("\u001b]133;A\u0007$ ");
    expect(recorded.map((entry) => [entry.command, entry.mark?.ordinal])).toEqual([
      ["ls", 1],
      ["pwd", 1],
    ]);
  });

  it("offers nothing the backend did not keep", async () => {
    const { controller, recorded, show, run } = await keeping(null);
    await run("date", "D;0");
    await show("\u001b]133;A\u0007$ ");
    await vi.waitFor(() => expect(recorded).toHaveLength(1));
    await vi.waitFor(() => expect(controller.copyTarget).toBeDefined());
    expect(controller.copyTarget?.fullOutput).toBeUndefined();
    expect(controller.outputTarget).toBeUndefined();
  });
});
