// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable no-await-in-loop -- each step of these tests settles before the next */

import { afterEach, describe, expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import type {
  GridSize,
  SessionClient,
  SessionEvents,
  SessionSpec,
  TerminalSession,
} from "@/ipc/index.ts";

import "@/app/styles.css";

import { type ConfigFeed, DEFAULT_TERMINAL_CONFIG, type TerminalConfig } from "./config.ts";
import { TerminalController } from "./controller.ts";
import { TerminalView } from "./TerminalView.tsx";

/** A session client the test drives by hand. */
class FakeSessions implements SessionClient {
  opened: { spec: SessionSpec; size: GridSize; events: SessionEvents }[] = [];
  session = {
    id: "1",
    write: vi.fn<TerminalSession["write"]>(async () => {}),
    writeBytes: vi.fn<TerminalSession["writeBytes"]>(async () => {}),
    resize: vi.fn<TerminalSession["resize"]>(async () => {}),
    acknowledge: vi.fn<TerminalSession["acknowledge"]>(async () => {}),
    close: vi.fn<TerminalSession["close"]>(async () => {}),
  } satisfies TerminalSession;
  #resolve: ((session: TerminalSession) => void) | undefined;

  open(spec: SessionSpec, size: GridSize, events: SessionEvents): Promise<TerminalSession> {
    this.opened.push({ spec, size, events });
    return new Promise((resolve) => {
      this.#resolve = resolve;
    });
  }

  resolveOpen() {
    this.#resolve?.(this.session);
  }
}

/** A feed the test changes by hand, as the settings hub changes one. */
class Feed implements ConfigFeed {
  config: TerminalConfig;
  listeners = new Set<() => void>();
  constructor(config: Partial<TerminalConfig> = {}) {
    this.config = { ...DEFAULT_TERMINAL_CONFIG, ...config };
  }
  current = () => this.config;
  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  };
  set(change: Partial<TerminalConfig>) {
    this.config = { ...this.config, ...change };
    for (const listener of this.listeners) listener();
  }
}

const controllers: TerminalController[] = [];
afterEach(() => {
  for (const controller of controllers.splice(0)) controller.dispose();
});

function setup(feed: Feed, extra: { copy?: (text: string) => void; ring?: () => void } = {}) {
  const sessions = new FakeSessions();
  const controller = new TerminalController(sessions, { config: feed, ...extra });
  controllers.push(controller);
  return { sessions, controller };
}

/** Inline sizes: these tests run with the app's styles but fix the pane's size. */
async function start(feed: Feed, extra: Parameters<typeof setup>[1] = {}) {
  const made = setup(feed, extra);
  await render(
    <div style={{ width: 640, height: 320 }}>
      <TerminalView controller={made.controller} className="h-full w-full" />
    </div>,
  );
  made.sessions.resolveOpen();
  await vi.waitFor(() => expect(made.controller.status.kind).toBe("running"));
  return made;
}

const write = (controller: TerminalController, text: string) =>
  new Promise<void>((resolve) => {
    controller.terminal.write(text, resolve);
  });

describe("the terminal follows its settings", () => {
  it("re-measures the cells and tells the session one new size for a font size change", async () => {
    const feed = new Feed();
    const { sessions, controller } = await start(feed);
    const resize = sessions.session.resize;
    const first = { cols: controller.terminal.cols, rows: controller.terminal.rows };
    resize.mockClear();

    feed.set({ size: 18 });
    expect(controller.terminal.options.fontSize).toBe(18);
    expect(controller.terminal.cols).toBeLessThan(first.cols);
    expect(controller.terminal.rows).toBeLessThan(first.rows);
    expect(resize).toHaveBeenCalledTimes(1);
    expect(resize).toHaveBeenLastCalledWith({
      cols: controller.terminal.cols,
      rows: controller.terminal.rows,
    });

    // Font, size and line height together are still one fit, so one resize.
    resize.mockClear();
    feed.set({ font: "Fira Code", size: 11, lineHeight: 1.6 });
    expect(controller.terminal.options.fontSize).toBe(11);
    expect(controller.terminal.options.lineHeight).toBe(1.6);
    expect(String(controller.terminal.options.fontFamily)).toContain("Fira Code");
    expect(resize).toHaveBeenCalledTimes(1);
  });

  it("sends nothing to the session for a change that leaves the cells alone", async () => {
    const feed = new Feed();
    const { sessions, controller } = await start(feed);
    sessions.session.resize.mockClear();
    feed.set({ cursor: "bar", cursorBlink: false, scheme: "contrast" });
    expect(controller.terminal.options.cursorStyle).toBe("bar");
    expect(controller.terminal.options.cursorBlink).toBe(false);
    expect(controller.terminal.options.minimumContrastRatio).toBe(7);
    feed.set({ copyOnSelect: true, paste: "always" });
    expect(sessions.session.resize).not.toHaveBeenCalled();
  });

  it("takes the scrollback at start and never changes it for a session that began", async () => {
    const feed = new Feed({ scrollback: 2_000 });
    const { controller } = await start(feed);
    expect(controller.terminal.options.scrollback).toBe(2_000);
    for (const scrollback of [50_000, 1_000, 100_000]) feed.set({ scrollback });
    expect(controller.terminal.options.scrollback).toBe(2_000);
    // A pane made afterwards starts with what the settings say now.
    const later = setup(feed).controller;
    expect(later.terminal.options.scrollback).toBe(100_000);
  });

  it("lets a pane whose session has not started take a new scrollback", () => {
    const feed = new Feed({ scrollback: 2_000 });
    const { controller } = setup(feed);
    feed.set({ scrollback: 7_000 });
    expect(controller.terminal.options.scrollback).toBe(7_000);
  });

  it("rings the bell as the host's setting says, read when the bell rings", async () => {
    const feed = new Feed();
    const ring = vi.fn<() => void>();
    const { controller } = await start(feed, { ring });
    const table = [
      ["off", "idle", 0],
      ["visual", "waiting", 0],
      ["sound", "waiting", 1],
    ] as const;
    for (const [bell, activity, rings] of table) {
      // Each row starts from a pane that was seen, with no ring behind it.
      controller.setWatched(true);
      controller.setWatched(false);
      ring.mockClear();
      feed.set({ bell });
      await write(controller, "\u0007");
      expect(controller.getActivity()).toBe(activity);
      expect(ring).toHaveBeenCalledTimes(rings);
    }
  });

  it("copies a selection only while Copy on select is on", async () => {
    const feed = new Feed();
    const copy = vi.fn<(text: string) => void>();
    const { controller } = await start(feed, { copy });
    await write(controller, "copy me");
    controller.terminal.selectAll();
    expect(copy).not.toHaveBeenCalled();
    controller.terminal.clearSelection();
    feed.set({ copyOnSelect: true });
    controller.terminal.selectAll();
    expect(copy).toHaveBeenCalledTimes(1);
    expect(copy.mock.calls[0]?.[0]).toContain("copy me");
    // An empty selection copies nothing.
    controller.terminal.clearSelection();
    expect(copy).toHaveBeenCalledTimes(1);
  });

  it("keeps the shell integration a session started with and takes the next one's", async () => {
    const on = new Feed({ shellIntegration: true });
    const started = await start(on);
    started.controller.setWatched(false);
    on.set({ shellIntegration: false });
    await write(started.controller, "\u001b]133;A\u0007$ ");
    expect(started.controller.getActivity()).toBe("waiting");

    const off = new Feed({ shellIntegration: false });
    const next = await start(off);
    next.controller.setWatched(false);
    await write(next.controller, "\u001b]133;A\u0007$ ");
    await write(next.controller, "\u001b]133;D;2\u0007");
    expect(next.controller.getActivity()).toBe("idle");
  });

  it.each([
    { active: true, blink: true },
    { active: false, blink: true },
    { active: true, blink: false },
  ])("retires the WebGL cursor with active=$active and blink=$blink", async ({ active, blink }) => {
    const intervals = vi.spyOn(window, "setInterval");
    const cleared = vi.spyOn(window, "clearInterval");
    const outside = document.body.appendChild(document.createElement("button"));
    try {
      const feed = new Feed({ cursorBlink: blink });
      const { controller, sessions } = await start(feed);
      const { terminal } = controller;
      await expect.poll(() => controller.rendererKind).toBe("webgl");
      controller.focus();
      await write(controller, "\x1b[?1004hX\r");
      // The WebGL cursor starts its 600 ms interval after the first blink.
      const cursorTimer = () => {
        const i = intervals.mock.calls.findLastIndex(([, delay]) => delay === 600);
        return intervals.mock.results[i]?.value;
      };
      await expect.poll(() => cursorTimer() !== undefined, { timeout: 3000 }).toBe(blink);
      const timer = cursorTimer();
      const timerCleared = () =>
        timer !== undefined && cleared.mock.calls.some(([handle]) => handle === timer);
      sessions.session.write.mockClear();
      if (!active) outside.focus();
      await expect
        .poll(() => sessions.session.write.mock.calls.flat().includes("\x1b[O"))
        .toBe(!active);
      sessions.session.write.mockClear();
      expect(timerCleared()).toBe(blink && !active);
      feed.set({ ligatures: true });
      expect(controller.rendererKind).toBe("dom");
      expect(document.activeElement).toBe(active ? terminal.textarea : outside);
      expect(terminal.options.cursorBlink).toBe(blink);
      expect(timerCleared()).toBe(blink);
      const cursorBlinks = () =>
        terminal.element
          ?.getAnimations({ subtree: true })
          .some(
            (animation) =>
              animation instanceof CSSAnimation &&
              animation.animationName.startsWith("blink_block_"),
          );
      await expect.poll(cursorBlinks).toBe(active && blink);
      expect(sessions.session.write).not.toHaveBeenCalled();
      if (!active) controller.focus();
      await userEvent.keyboard("k");
      await expect.poll(() => sessions.session.write.mock.calls.flat()).toContain("k");
    } finally {
      outside.remove();
      intervals.mockRestore();
      cleared.mockRestore();
    }
  });

  it("marks the terminal for the stylesheet when ligatures change", async () => {
    const feed = new Feed({ ligatures: true });
    const { controller } = await start(feed);
    const element = controller.terminal.element;
    expect(element?.getAttribute("data-ligatures")).toBe("on");
    expect(getComputedStyle(element!).fontVariantLigatures).toBe("normal");
    feed.set({ ligatures: false });
    expect(element?.getAttribute("data-ligatures")).toBe("off");
    expect(getComputedStyle(element!).fontVariantLigatures).toBe("none");
  });

  it("stops listening when it is disposed", () => {
    const feed = new Feed();
    const { controller } = setup(feed);
    expect(feed.listeners.size).toBe(1);
    controller.dispose();
    expect(feed.listeners.size).toBe(0);
  });
});
