// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { cdp, type Locator, page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import type { MakeRunner } from "@/features/terminal/find-session.ts";
import { FinderCore } from "@/features/terminal/find-worker-core.ts";
import { fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeVault, sharedFakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import type { GridSize, SessionClient } from "@/ipc/index.ts";

import { type LayoutNode, MIN_PANE_HEIGHT, MIN_PANE_WIDTH, paneIds } from "./layout.ts";
import { PaneTree, SEPARATOR_LABEL, fallbackMinimum, hiddenLabel } from "./PaneTree.tsx";

/** Where the fake workspace keeps its copy in storage. */
const KEPT = "e2e.tauminus.workspace";

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
  localStorage.removeItem(KEPT);
});

/** Sessions that record the sizes they were given and what was written to them, by session id. */
function recording(base: SessionClient) {
  const sizes = new Map<number, GridSize[]>();
  const writes = new Map<number, string[]>();
  const client: SessionClient = {
    async open(spec, size, events) {
      const session = await base.open(spec, size, events);
      sizes.set(session.id, [size]);
      writes.set(session.id, []);
      const resize = session.resize.bind(session);
      const write = session.write.bind(session);
      Object.assign(session, {
        resize: (next: GridSize) => {
          sizes.get(session.id)?.push(next);
          return resize(next);
        },
        write: (data: string) => {
          writes.get(session.id)?.push(data);
          return write(data);
        },
      });
      return session;
    },
  };
  return { client, sizes, writes };
}

/** How many finds `findHere` has run for. */
let findsHere = 0;
/**
 * Find's worker code, run in this thread after the current task as a worker
 * answers. These tests check where Find draws and what it says; a real
 * worker loads from the dev server, which a busy machine can hold up past
 * the tests' waits.
 */
const findHere: MakeRunner = (reply) => {
  findsHere += 1;
  const core = new FinderCore();
  let alive = true;
  return {
    post(message) {
      setTimeout(() => {
        if (alive) core.handle(message, (answer) => alive && reply(answer));
      }, 0);
    },
    terminate() {
      alive = false;
    },
  };
};

function setup(hosts = fakeHosts(), folders: string[] = [], renderer: "dom" | "auto" = "auto") {
  const projects = fakeProjects({
    home: "/home/me",
    folders: [{ host: null, path: "/home/me" }, ...folders.map((path) => ({ host: null, path }))],
  });
  const sessions = recording(fakeSessionsOver(projects));
  const app = new Workbench({
    sessions: sessions.client,
    renderer,
    projects,
    hosts,
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
    findRunner: findHere,
  });
  shells.push(app);
  return { app, projects, sessions };
}

/** The app with one terminal tab in Home, shown in a 1400 by 700 px window. */
async function opened(renderer: "dom" | "auto" = "auto") {
  const made = setup(undefined, [], renderer);
  await made.app.projects.load();
  const home = made.app.projects.getSnapshot().projects.find((p) => p.id === "home");
  if (!home) throw new Error("no Home");
  expect(made.app.tabs.newTerminalIn(home).ok).toBe(true);
  const view = await render(
    <div data-window style={{ width: 1400, height: 700 }}>
      <Root shell={made.app} />
    </div>,
  );
  await running(made.app);
  return { ...made, view };
}

const tab = (app: Workbench) => {
  const active = app.workspace.activeTab;
  if (!active) throw new Error("no tab");
  return active;
};
const section = (id: string) =>
  document.querySelector<HTMLElement>(`section[data-pane-id="${id}"]`)!;
const container = () => document.querySelector<HTMLElement>("[data-split-root]")!;
const sizesOf = (root: LayoutNode) => (root.kind === "split" ? root.sizes : []);

/** Every pane of the active tab has its session running. */
const running = (app: Workbench) =>
  vi.waitFor(() => {
    for (const id of paneIds(tab(app).root)) {
      expect(app.workspace.terminal(id)?.getStatus().kind).toBe("running");
    }
  });

/** The size the session of `paneId` was last given. */
function sessionSize(app: Workbench, sizes: Map<number, GridSize[]>, paneId: string) {
  const id = app.workspace.terminal(paneId)?.sessionId;
  return id === undefined ? undefined : sizes.get(id)?.at(-1);
}

/** The grid the terminal of `paneId` shows. */
function gridOf(app: Workbench, paneId: string) {
  const { cols, rows } = app.workspace.terminal(paneId)!.terminal;
  return { cols, rows };
}

/** Every line the terminal of `paneId` holds. */
function screenOf(app: Workbench, paneId: string) {
  const buffer = app.workspace.terminal(paneId)!.terminal.buffer.active;
  const lines: string[] = [];
  for (let y = 0; y < buffer.length; y += 1)
    lines.push(buffer.getLine(y)?.translateToString(true) ?? "");
  return lines.join("\n");
}

/** The app-wide toast that says `text`, announced politely. */
const toast = (text: string) => page.getByRole("status").filter({ hasText: text });

/** The first separator of the tab. */
const firstSeparator = () => document.querySelector<HTMLElement>('[role="separator"]')!;

/** Moves focus to what `locator` finds, as Tab would. */
function focusOn(locator: Locator) {
  const element = locator.element();
  if (!(element instanceof HTMLElement)) throw new Error("not an HTML element");
  element.focus();
}

async function split(app: Workbench, direction: "row" | "column") {
  expect(app.tabs.splitPane(direction).ok).toBe(true);
  await running(app);
}

/**
 * A tab on the production host "live", split with a local shell that has
 * focus: the production pane is the one that would be hidden.
 */
async function prodSplit() {
  // The fake signs in to vault.test with the shared vault.
  const vault = sharedFakeVault();
  if (!vault.unlocked()) await vault.create("correct horse");
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "live", address: "vault.test", tags: ["prod"] });
  const made = setup(hosts);
  await made.app.hosts.load();
  await made.app.projects.load();
  const host = made.app.hosts.getSnapshot().view.hosts.find((h) => h.label === "live")!;
  made.app.tabs.connectHost(host);
  await render(
    <div style={{ width: 1400, height: 700 }}>
      <Root shell={made.app} />
    </div>,
  );
  await running(made.app);
  const [live] = paneIds(tab(made.app).root);
  made.app.workspace.split("row", { kind: "local", project: "home" });
  await running(made.app);
  return { ...made, live: live! };
}

const prodLine = () => document.querySelector<HTMLElement>('[data-testid="prod-line"]');

function atCenter(element: Element) {
  const box = element.getBoundingClientRect();
  return element.ownerDocument.elementFromPoint(box.left + box.width / 2, box.top + box.height / 2);
}

function buttonAtCenter(button: Element) {
  return atCenter(button)?.closest("button");
}

async function hoverCopy(toolbar: Locator, name: string) {
  const button = toolbar.getByRole("button", { name });
  await userEvent.hover(button);
  await new Promise<void>((done) =>
    requestAnimationFrame(() => requestAnimationFrame(() => done())),
  );
  await expect.element(button).toBeVisible();
  expect(buttonAtCenter(button.element())).toBe(button.element());
}

const activeRecording = {
  id: "r1",
  title: "test",
  host: null,
  project: null,
  session: null,
  startedMs: null,
  durationMs: null,
  bytes: null,
  truncated: false,
  complete: false,
};

function checkOverlays(pane: Element, overlays: Element[]) {
  const bounds = pane.getBoundingClientRect();
  for (const [index, item] of overlays.entries()) {
    const rect = item.getBoundingClientRect();
    expect(rect.height).toBeGreaterThan(0);
    expect(rect.width).toBeGreaterThan(0);
    expect(rect.top).toBeGreaterThanOrEqual(bounds.top);
    expect(rect.bottom).toBeLessThanOrEqual(bounds.bottom);
    expect(rect.left).toBeGreaterThanOrEqual(bounds.left);
    expect(rect.right).toBeLessThanOrEqual(bounds.right);
    for (const other of overlays.slice(index + 1)) {
      const box = other.getBoundingClientRect();
      expect(
        rect.right <= box.left ||
          rect.left >= box.right ||
          rect.bottom <= box.top ||
          rect.top >= box.bottom,
      ).toBe(true);
    }
  }
}

describe("the look of a split", () => {
  it("reveals the actions for keyboard focus inside the controls only", async () => {
    const { app } = await opened();
    await split(app, "row");
    const [left, right] = paneIds(tab(app).root);
    await userEvent.hover(section(left!));
    const controls = section(right!).querySelector<HTMLElement>("[data-pane-controls]")!;
    const terminal = app.workspace.terminal(right!)!.terminal.textarea!;
    terminal.focus();
    expect(document.activeElement).toBe(terminal);
    await expect.poll(() => getComputedStyle(controls).opacity).toBe("0");
    controls.querySelector("button")!.focus();
    await expect.poll(() => getComputedStyle(controls).opacity).toBe("1");
    terminal.focus();
    await expect.poll(() => getComputedStyle(controls).opacity).toBe("0");
  });

  it.each([
    { name: "Maximize pane", atStart: false, both: false },
    { name: "Close pane", atStart: false, both: false },
    { name: "Broadcast", atStart: false, both: false },
    { name: "REC", atStart: false, both: false },
    { name: "Broadcast", atStart: false, both: true },
    { name: "REC", atStart: false, both: true },
    { name: "Maximize pane", atStart: true, both: false },
    { name: "Close pane", atStart: true, both: false },
    { name: "Broadcast", atStart: true, both: false },
    { name: "REC", atStart: true, both: false },
    { name: "Broadcast", atStart: true, both: true },
    { name: "REC", atStart: true, both: true },
  ])(
    "reveals a match under $name when Find opens and on F3 (at buffer start $atStart, both badges $both, #910)",
    async ({ name, atStart, both }) => {
      const { app } = await opened();
      await split(app, "row");
      const ids = paneIds(tab(app).root);
      const left = ids[0]!;
      app.workspace.focusPane(left);
      if (name === "Broadcast" || both) app.terminalInput.broadcast.set(ids);
      const pane = section(left);
      const controller = app.workspace.terminal(left)!;
      if (name === "REC" || both) controller.setRecording(activeRecording);
      const term = controller.terminal;
      const controls = pane.querySelector<HTMLElement>("[data-pane-controls]")!;
      const buttons = Array.from(controls.querySelectorAll("button"));
      const visible = () => {
        expect(getComputedStyle(controls).opacity).toBe("1");
        expect(buttons).toHaveLength(2);
        for (const button of buttons) expect(buttonAtCenter(button)).toBe(button);
        expect(pane.querySelector(".tm-block-sticky")).toBeNull();
      };
      await document.fonts.ready;
      await userEvent.hover(pane);
      await vi.waitFor(visible);
      const target = pane.querySelector(
        name === "Broadcast"
          ? '[data-testid="broadcast-badge"]'
          : name === "REC"
            ? "[data-recording]"
            : 'button[aria-label="' + name + '"]',
      )!;
      const grid = pane.querySelector(".xterm-screen")!.getBoundingClientRect();
      const cell = controller.cellSize();
      const box = target.getBoundingClientRect();
      // Use the left edge of Broadcast, outside both buttons.
      const x = box.left + (name === "Broadcast" ? cell.width : box.width / 2);
      const col = Math.min(term.cols - 1, Math.floor((x - grid.left) / cell.width));
      // Broadcast can sit below the buttons. Target its actual row at either scroll position.
      const start = atStart ? 0 : term.rows;
      const row = start + Math.max(0, Math.floor((box.top - grid.top) / cell.height));
      const buffer = term.buffer.active;
      const badges = [
        ...pane.querySelectorAll('[data-testid="broadcast-badge"], [data-recording]'),
      ];
      const resting = [controls, ...badges].map(
        (item) => [item, item.getBoundingClientRect()] as const,
      );
      const intersects = (element: Element, line = row, column = col) => {
        const rect = element.getBoundingClientRect();
        const leftEdge = grid.left + column * cell.width;
        const y = grid.top + (line - buffer.viewportY) * cell.height;
        return (
          leftEdge < rect.right &&
          leftEdge + cell.width > rect.left &&
          y < rect.bottom &&
          y + cell.height > rect.top
        );
      };
      await new Promise<void>((done) =>
        term.write(
          "\u001bc" + "\r\n".repeat(row) + " ".repeat(col) + "Q" + "\r\n".repeat(row),
          done,
        ),
      );
      const drawn = vi.spyOn(term, "registerDecoration");
      const active = getComputedStyle(term.element!)
        .getPropertyValue("--terminal-find-active")
        .trim();
      const cover = () => {
        term.scrollToLine(start);
        visible();
        expect(buffer.viewportY).toBe(start);
        expect(buffer.getLine(row)?.getCell(col)?.getChars()).toBe("Q");
        expect(intersects(target)).toBe(true);
        // The exposed edge of Broadcast isolates badge occlusion from the buttons.
        expect(name === "Broadcast" && intersects(controls)).toBe(false);
      };
      const covered = async (line = row, column = col, label = "1 of 1") =>
        vi.waitFor(() => {
          visible();
          expect(document.activeElement).toBe(pane.querySelector(".tm-find-input"));
          const hit = drawn.mock.calls.find(
            ([d]) => !d.marker.isDisposed && d.backgroundColor === active,
          )?.[0];
          expect(hit).toMatchObject({ x: column, width: 1, marker: { line } });
          const index = drawn.mock.calls.findIndex(([d]) => d === hit);
          const paint = drawn.mock.results[index]?.value?.element?.getBoundingClientRect();
          if (!paint) throw new Error("The active cell has not rendered");
          expect(Math.round((paint.left - grid.left) / cell.width)).toBe(column);
          expect(paint.top).toBeCloseTo(grid.top + (line - buffer.viewportY) * cell.height, 0);
          expect(buffer.getLine(line)?.getCell(column)?.getChars()).toBe("Q");
          expect(line - buffer.viewportY).toBeGreaterThanOrEqual(0);
          expect(line - buffer.viewportY).toBeLessThan(term.rows);
          const bar = pane.querySelector(".tm-find")!;
          expect(bar.querySelector(".tm-find-count")?.textContent).toBe(label);
          expect(bar.querySelector("output")?.textContent).toBe(label);
          expect(bar.getBoundingClientRect().right).toBeLessThanOrEqual(
            controls.getBoundingClientRect().left,
          );
          const overlays = [controls, bar, ...badges];
          checkOverlays(pane, overlays);
          return overlays.some((item) => intersects(item, line, column));
        });
      cover();
      controller.find.open("Q");
      const onOpen = await covered();
      if (!atStart) cover();
      await userEvent.keyboard("{F3}");
      expect({ onOpen, onF3: await covered() }).toEqual({ onOpen: false, onF3: false });
      const close = async () => {
        await userEvent.keyboard("{Escape}");
        await vi.waitFor(() => {
          expect(pane.querySelector(".tm-find")).toBeNull();
          visible();
          checkOverlays(pane, [controls, ...badges]);
          for (const [item, rect] of resting) {
            expect(item.getBoundingClientRect()).toMatchObject({ left: rect.left, top: rect.top });
          }
        });
      };
      if (!atStart) return close();
      // Put a second hit under the displaced controls, then step there and back.
      const moved = target.getBoundingClientRect();
      const nextCol = Math.min(
        term.cols - 1,
        Math.floor((moved.left + moved.width / 2 - grid.left) / cell.width),
      );
      const next = Math.min(
        term.rows - 1,
        Math.floor((moved.top + moved.height / 2 - grid.top) / cell.height),
      );
      expect(next).toBeGreaterThan(row);
      expect(intersects(target, next, nextCol)).toBe(true);
      await new Promise<void>((done) =>
        term.write("\u001b[" + (next + 1) + ";" + (nextCol + 1) + "HQ", done),
      );
      await vi.waitFor(() => expect(controller.find.state.count).toBe(2));
      await userEvent.keyboard("{F3}");
      expect(await covered(next, nextCol, "2 of 2")).toBe(false);
      await userEvent.keyboard("{F3}");
      expect(await covered(row, col, "1 of 2")).toBe(false);
      await close();
      expect(intersects(target)).toBe(true);
    },
  );

  it.each(["Broadcast", "REC", "both", "both in a short pane"])(
    "keeps row zero and the command toolbar clear with %s through Find and Escape (#910)",
    async (badge) => {
      const { app } = await opened();
      await split(app, "row");
      const ids = paneIds(tab(app).root);
      const left = ids[0]!;
      app.workspace.focusPane(left);
      const pane = section(left);
      const controller = app.workspace.terminal(left)!;
      if (badge !== "REC") app.terminalInput.broadcast.set(ids);
      if (badge !== "Broadcast") controller.setRecording(activeRecording);
      await document.fonts.ready;
      const term = controller.terminal;
      const grid = pane.querySelector(".xterm-screen")!;
      if (badge === "both in a short pane") {
        pane.style.width = "320px";
        pane.style.height = "90px";
      }
      await vi.waitFor(() =>
        expect(grid.getBoundingClientRect().height).toBeLessThan(
          pane.getBoundingClientRect().height,
        ),
      );
      const controls = pane.querySelector("[data-pane-controls]")!;
      const marked = "\u001b]133;A\u0007$ \u001b]133;B\u0007";
      await new Promise<void>((done) =>
        term.write(
          "\u001bc" + marked + "echo Q\r\n\u001b]133;C\u0007Q\r\n\u001b]133;D;0\u0007" + marked,
          done,
        ),
      );
      await userEvent.hover(pane);
      const cells = grid.getBoundingClientRect();
      grid.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          clientX: cells.left + 5,
          clientY: cells.top + controller.cellSize().height / 2,
        }),
      );
      const drawn = vi.spyOn(term, "registerDecoration");
      const active = getComputedStyle(term.element!)
        .getPropertyValue("--terminal-find-active")
        .trim();
      const toolbarOverlays = () => {
        const toolbar = pane.querySelector(".tm-block-bar")!;
        const badges = [
          ...pane.querySelectorAll('[data-testid="broadcast-badge"], [data-recording]'),
        ];
        expect(badges).toHaveLength(badge.startsWith("both") ? 2 : 1);
        expect(getComputedStyle(controls).opacity).toBe("1");
        for (const name of ["Copy command", "Copy output", "Maximize pane", "Close pane"]) {
          const button = pane.querySelector('button[aria-label="' + name + '"]')!;
          expect(buttonAtCenter(button)).toBe(button);
        }
        return [controls, ...badges, toolbar];
      };
      const check = (row: number) =>
        vi.waitFor(() => {
          const bar = pane.querySelector(".tm-find")!;
          const label = row + 1 + " of 2";
          expect(bar.querySelector(".tm-find-count")?.textContent).toBe(label);
          expect(bar.querySelector("output")?.textContent).toBe(label);
          const index = drawn.mock.calls.findIndex(
            ([d]) => !d.marker.isDisposed && d.backgroundColor === active,
          );
          expect(drawn.mock.calls[index]?.[0]).toMatchObject({
            x: row === 0 ? 7 : 0,
            marker: { line: row },
          });
          const paint = drawn.mock.results[index]?.value?.element;
          if (!paint) throw new Error("Waiting for the active cell");
          checkOverlays(pane, [...toolbarOverlays(), bar, paint]);
        });
      controller.find.open("Q");
      await check(0);
      await userEvent.keyboard("{F3}");
      await check(1);
      await userEvent.keyboard("{F3}");
      await check(0);
      await userEvent.keyboard("{Escape}");
      await vi.waitFor(() => {
        expect(pane.querySelector(".tm-find")).toBeNull();
        checkOverlays(pane, toolbarOverlays());
      });
    },
  );

  it.each(["short", "dense"])(
    "keeps copy targets clear of pane controls with %s output (#899)",
    async (kind) => {
      const { app } = await opened();
      await split(app, "row");
      const [left] = paneIds(tab(app).root);
      const pane = section(left!);
      const controller = app.workspace.terminal(left!)!;
      const term = controller.terminal;
      await document.fonts.ready;
      term.options.letterSpacing = Math.floor(
        (7 - controller.cellSize().width) * window.devicePixelRatio,
      );
      pane.style.width = "320px";
      const grid = pane.querySelector(".xterm-screen")!;
      await vi.waitFor(() =>
        expect(Math.abs(320 - grid.getBoundingClientRect().width)).toBeLessThan(55),
      );
      expect(pane.getBoundingClientRect().width).toBe(320);
      const header = "QA_PS_PROFILE> ";
      const command = kind === "short" ? "echo report" : "a".repeat(term.cols - header.length - 1);
      const output = kind === "short" ? "report" : "x".repeat(term.cols - 1);
      const marked = "\u001b]133;A\u0007" + header + "\u001b]133;B\u0007";
      await new Promise<void>((done) =>
        term.write(
          "\u001bc" +
            marked +
            command +
            "\r\n\u001b]133;C\u0007" +
            output +
            "\r\n\u001b]133;D;7\u0007" +
            marked,
          done,
        ),
      );
      await userEvent.hover(pane);
      const corner = pane.querySelector<HTMLElement>("[data-pane-controls]")!;
      await vi.waitFor(() => expect(getComputedStyle(corner).pointerEvents).toBe("auto"));
      await userEvent.hover(pane);
      const cells = grid.getBoundingClientRect();
      grid.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          clientX: cells.left + 5,
          clientY: cells.top + controller.cellSize().height / 2,
        }),
      );
      const toolbar = page.getByRole("toolbar", { name: /^Command/u });
      await expect.element(toolbar).toBeVisible();
      for (const name of ["Copy command", "Copy output", "Maximize pane", "Close pane"]) {
        const button = pane.querySelector("button[aria-label='" + name + "']")!;
        expect(buttonAtCenter(button)).toBe(button);
      }
      const box = toolbar.element().getBoundingClientRect();
      const controls = corner.getBoundingClientRect();
      expect(
        box.right <= controls.left || box.top >= controls.bottom || box.bottom <= controls.top,
      ).toBe(true);
      await hoverCopy(toolbar, "Copy command");
      await hoverCopy(toolbar, "Copy output");
    },
  );

  it("draws no line and dims nothing while the tab holds one pane", async () => {
    const { app } = await opened();
    const [only] = paneIds(tab(app).root);
    expect(section(only!).classList.contains("pane-dim")).toBe(false);
    expect(getComputedStyle(container()).borderTopWidth).toBe("0px");
    // The one pane is a card of its own.
    expect(getComputedStyle(section(only!)).borderTopLeftRadius).toBe("10px");
    expect(document.querySelector('[role="separator"]')).toBeNull();
  });

  it("dims the panes without focus to 62% and frames none, the focused one included", async () => {
    const { app } = await opened();
    await split(app, "row");
    const [left, right] = paneIds(tab(app).root);
    expect(tab(app).focused).toBe(right);
    await expect.poll(() => section(left!).classList.contains("pane-dim")).toBe(true);
    expect(section(right!).classList.contains("pane-dim")).toBe(false);
    await expect
      .poll(() => getComputedStyle(section(left!).querySelector(".terminal-host")!).opacity)
      .toBe("0.62");
    expect(getComputedStyle(section(right!).querySelector(".terminal-host")!).opacity).toBe("1");
    for (const id of [left!, right!]) {
      const style = getComputedStyle(section(id));
      expect(style.boxShadow).toBe("none");
      expect(style.borderTopWidth).toBe("0px");
      expect(style.outlineStyle).toBe("none");
    }
    // The shared perimeter clips the outside, with smaller radii facing the gap.
    const outer = getComputedStyle(container());
    expect(outer.borderTopWidth).toBe("0px");
    expect(outer.backgroundColor).toBe("rgba(0, 0, 0, 0)");
    expect(outer.borderTopLeftRadius).toBe("10px");
    expect(outer.overflow).toBe("hidden");
    expect(getComputedStyle(section(left!)).borderTopRightRadius).toBe("2px");
    expect(getComputedStyle(section(right!)).borderTopLeftRadius).toBe("2px");
    const gap =
      section(right!).getBoundingClientRect().left - section(left!).getBoundingClientRect().right;
    expect(gap).toBeCloseTo(4, 0);

    // Focus moves the dim.
    app.workspace.focusPane(left!);
    await expect.poll(() => section(right!).classList.contains("pane-dim")).toBe(true);
    expect(section(left!).classList.contains("pane-dim")).toBe(false);
  });

  it("puts no frame and no bar on a production pane", async () => {
    const { app, live } = await prodSplit();
    await expect.poll(() => section(live).dataset["prodHost"]).toBe("true");
    expect(section(live).className).not.toMatch(/ring|border|outline/u);
    expect(getComputedStyle(section(live)).boxShadow).toBe("none");
    // Nothing is drawn into the terminal area (7.1-R6): the work area's line says it.
    expect(section(live).querySelector('[data-testid="prod-status"]')).toBeNull();
    expect(section(live).textContent).not.toContain("PROD");
    expect(tab(app).focused).not.toBe(live);
  });

  it("draws the 2 px production line over the work area while a prod pane has focus", async () => {
    const { app, live } = await prodSplit();
    // The new local pane has focus: no line.
    expect(prodLine()).toBeNull();
    app.workspace.focusPane(live);
    await expect.poll(prodLine).not.toBeNull();
    const drawn = prodLine()!.getBoundingClientRect();
    const area = prodLine()!.parentElement!.getBoundingClientRect();
    expect(drawn.height).toBe(2);
    expect(drawn.top).toBe(area.top);
    expect(drawn.width).toBe(area.width);
    // The prod colour, as the theme resolves it.
    const probe = document.createElement("div");
    probe.className = "bg-prod";
    document.body.append(probe);
    const prod = getComputedStyle(probe).backgroundColor;
    probe.remove();
    expect(prod).not.toBe("rgba(0, 0, 0, 0)");
    expect(getComputedStyle(prodLine()!).backgroundColor).toBe(prod);
    // No pane carries a frame, the prod one included.
    for (const id of paneIds(tab(app).root)) {
      expect(getComputedStyle(section(id)).boxShadow).toBe("none");
    }
    app.workspace.focusPane(paneIds(tab(app).root).find((id) => id !== live)!);
    await expect.poll(prodLine).toBeNull();
  });
});

describe("separators", () => {
  it("retains a bottom prompt while shrinking a stacked DOM terminal", async () => {
    const { app, sessions } = await opened("dom");
    const id = paneIds(tab(app).root)[0]!;
    const term = app.workspace.terminal(id)!.terminal;
    const full = term.rows;
    await split(app, "column");
    await expect.poll(() => term.rows).toBeLessThan(full);
    const rows = section(id).querySelector(".xterm-rows")!;
    const initial = term.rows;
    const output = "\r\n".repeat(initial) + "W".repeat(term.cols + 1) + "bottom-prompt";
    await new Promise<void>((done) => term.write(output, done));
    await expect.poll(() => rows.lastElementChild?.textContent).toContain("bottom-prompt");
    const frames: string[] = [];
    const sub = term.onResize(() => frames.push(rows.lastElementChild?.textContent ?? ""));
    onTestFinished(() => sub.dispose());
    let writes = 0;
    const stream = window.setInterval(() => {
      term.write("\rWbottom-prompt " + ++writes);
    }, 16);
    onTestFinished(() => window.clearInterval(stream));
    await expect.poll(() => writes).toBeGreaterThan(0);
    focusOn(page.getByRole("separator", { name: SEPARATOR_LABEL.column }));
    await userEvent.keyboard("{ArrowUp}");
    await expect.poll(() => term.rows).toBeLessThan(initial);
    window.clearInterval(stream);
    await expect.poll(() => sessionSize(app, sessions.sizes, id)).toEqual(gridOf(app, id));
    await expect
      .poll(() => rows.lastElementChild?.textContent)
      .toContain("bottom-prompt " + writes);
    expect(frames.length).toBeGreaterThan(0);
    for (const frame of frames) expect(frame).toContain("bottom-prompt");
  });

  it("keeps the last rendered DOM prompt through a split grid resize until repaint", async () => {
    const { app, sessions } = await opened("dom");
    await split(app, "row");
    const id = paneIds(tab(app).root)[0]!;
    const term = app.workspace.terminal(id)!.terminal;
    const rows = section(id).querySelector(".xterm-rows")!;
    await new Promise<void>((done) => term.write("steady-prompt", done));
    await expect.poll(() => rows.textContent).toContain("steady-prompt");
    const frames: string[] = [];
    const sub = term.onResize(() => frames.push(rows.textContent ?? ""));
    onTestFinished(() => sub.dispose());
    focusOn(page.getByRole("separator", { name: SEPARATOR_LABEL.row }));
    await userEvent.keyboard("{ArrowRight}");
    await expect.poll(() => frames.length).toBeGreaterThan(0);
    await expect.poll(() => sessionSize(app, sessions.sizes, id)).toEqual(gridOf(app, id));
    for (const frame of frames) expect(frame).toContain("steady-prompt");
    await expect.poll(() => rows.textContent).toContain("steady-prompt");
  });

  it("are separators with a name and a value that arrow keys move", async () => {
    const { app } = await opened();
    await split(app, "row");
    const separator = page.getByRole("separator", { name: SEPARATOR_LABEL.row });
    await expect.element(separator).toHaveAttribute("aria-valuenow", "50");
    await expect.element(separator).toHaveAttribute("aria-orientation", "vertical");
    focusOn(separator);
    await userEvent.keyboard("{ArrowRight}");
    await expect.element(separator).toHaveAttribute("aria-valuenow", "55");
    expect(sizesOf(tab(app).root)).toEqual([55, 45]);
    await userEvent.keyboard("{ArrowLeft}{ArrowLeft}");
    await expect.element(separator).toHaveAttribute("aria-valuenow", "45");
    expect(sizesOf(tab(app).root)).toEqual([45, 55]);
  });

  it("report their limits in percent from the pixel minimums when the panes fit", async () => {
    const { app } = await opened();
    await split(app, "row");
    const separator = page.getByRole("separator", { name: SEPARATOR_LABEL.row });
    await expect.element(separator).toHaveAttribute("aria-valuenow", "50");
    const element = separator.element();
    const min = Number(element.getAttribute("aria-valuemin"));
    const max = Number(element.getAttribute("aria-valuemax"));
    // 260 px of the 1381 px the two panes share.
    const width = container().clientWidth - 1;
    expect(min).toBeCloseTo((MIN_PANE_WIDTH / width) * 100, 0);
    expect(max).toBeCloseTo(100 - min, 3);
  });

  it("move up and down between stacked panes", async () => {
    const { app } = await opened();
    await split(app, "column");
    const separator = page.getByRole("separator", { name: SEPARATOR_LABEL.column });
    await expect.element(separator).toHaveAttribute("aria-orientation", "horizontal");
    focusOn(separator);
    await userEvent.keyboard("{ArrowDown}");
    await expect.element(separator).toHaveAttribute("aria-valuenow", "55");
    expect(sizesOf(tab(app).root)).toEqual([55, 45]);
  });

  it("stop at 260 px for panes side by side", async () => {
    const { app } = await opened();
    await split(app, "row");
    const [left, right] = paneIds(tab(app).root);
    const separator = page.getByRole("separator", { name: SEPARATOR_LABEL.row });
    focusOn(separator);
    await userEvent.keyboard("{End}");
    await expect
      .poll(() => section(right!).getBoundingClientRect().width)
      .toBeLessThan(MIN_PANE_WIDTH + 1);
    expect(section(right!).getBoundingClientRect().width).toBeGreaterThanOrEqual(
      MIN_PANE_WIDTH - 0.5,
    );
    // At the stop, more presses change nothing.
    const kept = sizesOf(tab(app).root);
    await userEvent.keyboard("{ArrowRight}{ArrowRight}");
    expect(sizesOf(tab(app).root)).toEqual(kept);
    await userEvent.keyboard("{Home}");
    await expect
      .poll(() => section(left!).getBoundingClientRect().width)
      .toBeLessThan(MIN_PANE_WIDTH + 1);
    expect(section(left!).getBoundingClientRect().width).toBeGreaterThanOrEqual(
      MIN_PANE_WIDTH - 0.5,
    );
  });

  it("stop at 120 px for stacked panes", async () => {
    const { app } = await opened();
    await split(app, "column");
    const [, bottom] = paneIds(tab(app).root);
    const separator = page.getByRole("separator", { name: SEPARATOR_LABEL.column });
    focusOn(separator);
    await userEvent.keyboard("{End}");
    await expect
      .poll(() => section(bottom!).getBoundingClientRect().height)
      .toBeLessThan(MIN_PANE_HEIGHT + 1);
    expect(section(bottom!).getBoundingClientRect().height).toBeGreaterThanOrEqual(
      MIN_PANE_HEIGHT - 0.5,
    );
  });

  it("paint nothing on hover, focus or drag; only the pointer changes", async () => {
    const { app } = await opened();
    await split(app, "row");
    const sep = document.querySelector<HTMLElement>('[role="separator"]')!;
    const look = () => {
      const style = getComputedStyle(sep);
      return [style.backgroundColor, style.boxShadow, style.outlineStyle];
    };
    const quiet = ["rgba(0, 0, 0, 0)", "none", "none"];
    expect(look()).toEqual(quiet);
    expect(getComputedStyle(sep).cursor).toBe("col-resize");
    expect(sep.getBoundingClientRect().width).toBe(4);
    await userEvent.hover(sep);
    expect(look()).toEqual(quiet);
    sep.focus();
    expect(look()).toEqual(quiet);
  });

  it("keep every pane of a nested split at its minimum", async () => {
    const { app } = await opened();
    await split(app, "row");
    // The right pane splits again side by side inside a stack: left | ((a | b) over c).
    await split(app, "column");
    const [, top] = paneIds(tab(app).root);
    app.workspace.focusPane(top!);
    await split(app, "row");
    const [first, a, b] = paneIds(tab(app).root);
    const outer = document.querySelector<HTMLElement>(
      `[role="separator"][aria-controls="${first}"]`,
    )!;
    outer.focus();
    await userEvent.keyboard("{End}");
    await expect
      .poll(() => section(b!).getBoundingClientRect().width)
      .toBeLessThan(MIN_PANE_WIDTH + 2);
    for (const id of [a!, b!]) {
      expect(section(id).getBoundingClientRect().width).toBeGreaterThanOrEqual(
        MIN_PANE_WIDTH - 0.5,
      );
    }
  });

  it("leave the saved ratios alone when the window is too small for the minimums", async () => {
    const { app } = setup();
    await app.projects.load();
    const home = app.projects.getSnapshot().projects.find((p) => p.id === "home")!;
    app.tabs.newTerminalIn(home);
    app.tabs.splitPane("row");
    app.tabs.splitPane("row");
    const before = sizesOf(tab(app).root);
    await render(
      <div style={{ width: 400, height: 200 }}>
        <PaneTree workspace={app.workspace} tab={tab(app)} />
      </div>,
    );
    await running(app);
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(document.querySelectorAll("section[data-pane-id]")).toHaveLength(3);
    expect(sizesOf(tab(app).root)).toEqual(before);
  });

  it("fall back to percent limits that still move when the window is too small", async () => {
    const errors: string[] = [];
    const onError = (event: ErrorEvent) => errors.push(event.message);
    window.addEventListener("error", onError);
    try {
      const { app } = setup();
      await app.projects.load();
      const home = app.projects.getSnapshot().projects.find((p) => p.id === "home")!;
      app.tabs.newTerminalIn(home);
      app.tabs.splitPane("row");
      app.tabs.splitPane("row");
      const view = await render(
        <div data-testid="window" style={{ width: 1400, height: 400 }}>
          <PaneTree workspace={app.workspace} tab={tab(app)} />
        </div>,
      );
      await running(app);
      // Three panes fit in 1400 px: pixel limits.
      await expect
        .poll(() => Number(firstSeparator().getAttribute("aria-valuemin")))
        .toBeGreaterThan(18);
      // The window shrinks below three panes' minimum.
      view.getByTestId("window").element().setAttribute("style", "width: 400px; height: 400px");
      await expect
        .poll(() => firstSeparator().getAttribute("aria-valuemin"))
        .toBe(fallbackMinimum(3).slice(0, -1));
      const min = Number(firstSeparator().getAttribute("aria-valuemin"));
      const max = Number(firstSeparator().getAttribute("aria-valuemax"));
      const now = Number(firstSeparator().getAttribute("aria-valuenow"));
      expect(max).toBeCloseTo(100 - 2 * min, 3);
      expect(now).toBeGreaterThanOrEqual(min);
      expect(now).toBeLessThanOrEqual(max);
      firstSeparator().focus();
      await userEvent.keyboard("{ArrowRight}");
      await expect
        .poll(() => Number(firstSeparator().getAttribute("aria-valuenow")))
        .toBeCloseTo(now + 5, 3);
      await new Promise((resolve) => setTimeout(resolve, 100));
      expect(errors.filter((message) => /ResizeObserver/u.test(message))).toEqual([]);
    } finally {
      window.removeEventListener("error", onError);
    }
  });

  it("refuse a split the panes cannot fit, and say why in a toast over the rail", async () => {
    const { app, view } = await opened();
    // The tree is folded into the rail, where the hosts panel shows no notice.
    app.windowLayout.setSidebarForm("rail");
    await expect.poll(() => document.querySelector('[data-form="tree"]')).toBeNull();
    // The window narrows until the work area holds two panes side by side, not three.
    const chrome = 1400 - container().clientWidth;
    view.container.querySelector<HTMLElement>("[data-window]")!.style.width =
      `${String(chrome + 600)}px`;
    await expect.poll(() => container().clientWidth).toBe(600);
    await new Promise(requestAnimationFrame);
    await split(app, "row");
    expect(app.tabs.splitPane("row")).toEqual({
      ok: false,
      reason: "No room for another pane side by side",
    });
    const errors = page.getByRole("alert");
    const horizontal = errors.filter({ hasText: "No room for another pane side by side" });
    await expect.element(horizontal).toBeVisible();
    expect(paneIds(tab(app).root)).toHaveLength(2);
    // Room for two stacked panes, not three.
    app.tabs.setWorkArea({ width: 542, height: 300 });
    await split(app, "column");
    expect(app.tabs.splitPane("column").ok).toBe(false);
    const vertical = errors.filter({ hasText: "No room for another pane top and bottom" });
    await expect.element(vertical).toBeVisible();
    await expect.element(horizontal).toBeVisible();
    await horizontal.getByRole("button", { name: "Dismiss" }).click();
    await expect.element(horizontal).not.toBeInTheDocument();
    await expect.element(vertical).toBeVisible();
    expect(paneIds(tab(app).root)).toHaveLength(3);
  });
});

describe("a resize", () => {
  it("reports the new grid to the session", async () => {
    const { app, sessions } = await opened();
    await split(app, "row");
    const [left, right] = paneIds(tab(app).root);
    await expect.poll(() => sessionSize(app, sessions.sizes, left!)).toEqual(gridOf(app, left!));
    const before = gridOf(app, left!);
    focusOn(page.getByRole("separator", { name: SEPARATOR_LABEL.row }));
    await userEvent.keyboard("{ArrowRight}{ArrowRight}");
    await expect.poll(() => gridOf(app, left!).cols).toBeGreaterThan(before.cols);
    await expect.poll(() => sessionSize(app, sessions.sizes, left!)).toEqual(gridOf(app, left!));
    await expect.poll(() => sessionSize(app, sessions.sizes, right!)).toEqual(gridOf(app, right!));
  });

  it("shows columns by rows in the pane for 900 ms", async () => {
    const { app } = await opened();
    await split(app, "row");
    const [left] = paneIds(tab(app).root);
    const badge = () => section(left!).querySelector<HTMLElement>("[data-pane-size]")!;
    expect(badge().dataset["shown"]).toBe("false");
    focusOn(page.getByRole("separator", { name: SEPARATOR_LABEL.row }));
    await userEvent.keyboard("{ArrowRight}");
    await expect.poll(() => badge().dataset["shown"]).toBe("true");
    const { cols, rows } = gridOf(app, left!);
    expect(badge().textContent).toBe(`${cols}×${rows}`);
    await expect.poll(() => badge().dataset["shown"], { timeout: 3000 }).toBe("false");
  });
});

async function maximisedSplit() {
  const made = await opened();
  const { app } = made;
  await split(app, "row");
  const [left, right] = paneIds(tab(app).root);
  focusOn(page.getByRole("separator", { name: SEPARATOR_LABEL.row }));
  await userEvent.keyboard("{ArrowRight}{ArrowRight}");
  expect(sizesOf(tab(app).root)).toEqual([60, 40]);
  app.workspace.focusPane(right!);
  return { ...made, left: left!, right: right! };
}

describe("maximise and restore", () => {
  it("keeps keyboard focus on the control that selects an inactive pane", async () => {
    const { app, left } = await maximisedSplit();
    const maximize = section(left).querySelector<HTMLButtonElement>(
      '[aria-label="Maximize pane"]',
    )!;
    maximize.focus();
    await expect.poll(() => tab(app).focused).toBe(left);
    expect(document.activeElement).toBe(maximize);
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => section(left).dataset["maximized"]).toBe("true");
  });

  it("keeps the split ratio, the selected tab, the content and the focus", async () => {
    const { app, sessions, left, right } = await maximisedSplit();
    const tabId = tab(app).id;
    const root = tab(app).root;
    await userEvent.keyboard("echo kept{Enter}");
    await expect.poll(() => screenOf(app, right)).toContain("kept");
    await expect.poll(() => sessionSize(app, sessions.sizes, right)).toEqual(gridOf(app, right));
    const small = gridOf(app, right);
    const leftSizes = sessions.sizes.get(app.workspace.terminal(left)!.sessionId!)!.length;

    app.tabs.toggleMaximize();
    expect(app.getState().maximized).toBe(tabId);
    // The pane fills the tab; the other stays mounted, inert and hidden.
    await expect.poll(() => section(right).dataset["maximized"]).toBe("true");
    expect(getComputedStyle(section(right)).borderTopRightRadius).toBe("10px");
    const box = container().getBoundingClientRect();
    await expect.poll(() => section(right).getBoundingClientRect().width).toBe(box.width);
    expect(section(left).hasAttribute("inert")).toBe(true);
    expect(getComputedStyle(section(left)).visibility).toBe("hidden");
    expect(section(right).hasAttribute("inert")).toBe(false);
    expect(section(right).classList.contains("pane-dim")).toBe(false);
    // The shown pane's session takes the larger grid, the hidden one's nothing.
    await expect.poll(() => gridOf(app, right).cols).toBeGreaterThan(small.cols);
    await expect.poll(() => sessionSize(app, sessions.sizes, right)).toEqual(gridOf(app, right));
    expect(sessions.sizes.get(app.workspace.terminal(left)!.sessionId!)).toHaveLength(leftSizes);
    expect(tab(app).root).toBe(root);
    // The separator neither moves nor takes focus.
    const separator = document.querySelector<HTMLElement>('[role="separator"]')!;
    expect(separator.hasAttribute("inert")).toBe(true);
    expect(separator.getAttribute("aria-disabled")).toBe("true");

    app.tabs.toggleMaximize();
    expect(app.getState().maximized).toBeUndefined();
    await expect.poll(() => section(left).hasAttribute("inert")).toBe(false);
    expect(tab(app).root).toBe(root);
    expect(sizesOf(tab(app).root)).toEqual([60, 40]);
    expect(app.workspace.getSnapshot().activeTabId).toBe(tabId);
    expect(section(right).contains(document.activeElement)).toBe(true);
    expect(screenOf(app, right)).toContain("kept");
    // The viewport fits again and tells the session.
    await expect.poll(() => gridOf(app, right)).toEqual(small);
    await expect.poll(() => sessionSize(app, sessions.sizes, right)).toEqual(small);
  });

  it("does nothing on a tab of one pane", async () => {
    const { app } = await opened();
    app.tabs.toggleMaximize();
    expect(app.getState().maximized).toBeUndefined();
    expect(container().dataset["maximized"]).toBe("false");
  });

  it("restores the panes when focus moves to a pane it hides", async () => {
    const { app, left, right } = await maximisedSplit();
    app.tabs.toggleMaximize();
    expect(app.commands.run("pane.focusLeft")).not.toBe(false);
    expect(app.getState().maximized).toBeUndefined();
    expect(tab(app).focused).toBe(left);
    await expect.poll(() => section(left).hasAttribute("inert")).toBe(false);
    await expect.poll(() => section(left).contains(document.activeElement)).toBe(true);
    expect(section(right).classList.contains("pane-dim")).toBe(true);
  });

  it("restores the panes for a split, which shows the new pane", async () => {
    const { app } = await maximisedSplit();
    app.tabs.toggleMaximize();
    await split(app, "column");
    expect(app.getState().maximized).toBeUndefined();
    expect(paneIds(tab(app).root)).toHaveLength(3);
    await expect.poll(() => document.querySelectorAll("section[inert]").length).toBe(0);
  });

  it("restores the panes when the shown pane closes, and stays when a hidden one does", async () => {
    const { app, left, right } = await maximisedSplit();
    await split(app, "row");
    const third = tab(app).focused;
    app.tabs.toggleMaximize();
    // A hidden pane whose shell exits cleanly closes; the shown one stays maximised.
    app.workspace.closePane(left);
    expect(app.getState().maximized).toBe(tab(app).id);
    // Closing the shown pane shows what is left.
    app.workspace.closePane(third);
    expect(app.getState().maximized).toBeUndefined();
    expect(paneIds(tab(app).root)).toEqual([right]);
  });

  it("stays with its tab across a tab switch and ends when the tab closes", async () => {
    const { app } = await maximisedSplit();
    const first = tab(app).id;
    app.tabs.toggleMaximize();
    const home = app.projects.getSnapshot().projects.find((p) => p.id === "home")!;
    app.tabs.newTerminalIn(home);
    expect(container().dataset["maximized"]).not.toBe("true");
    app.workspace.activateTab(first);
    await expect.poll(() => container().dataset["maximized"]).toBe("true");
    app.workspace.closeTab(first);
    expect(app.getState().maximized).toBeUndefined();
  });

  it.each([
    { width: 320, height: 111, rec: false },
    { width: 260, height: 111, rec: true },
    { width: 320, height: 90, rec: false },
    { width: 176, height: 58, rec: false },
    { width: 176, height: 58, rec: true },
    { width: 140, height: 90, rec: false },
    { width: 140, height: 90, rec: true },
    { width: 176, height: 58, rec: false, last: true },
    { width: 176, height: 58, rec: true, last: true },
    { width: 176, height: 55, rec: true, last: true },
    { width: 176, height: 54, rec: false, last: true },
    { width: 176, height: 54, rec: true, last: true },
    { width: 176, height: 48, rec: true, last: true },
    { width: 176, height: 48, rec: false, last: true, density: "compact" },
    { width: 176, height: 58, rec: true, last: true, density: "comfortable" },
    { width: 176, height: 54, rec: false, last: true, density: "comfortable" },
    { width: 168, height: 58, rec: true },
    { width: 168, height: 58, rec: false },
    { width: 176, height: 58, rec: true, hits: 10 },
    { width: 176, height: 58, rec: false, hits: 10 },
    { width: 192, height: 111, rec: false },
    { width: 192, height: 111, rec: true },
    { width: 183, height: 58, rec: false },
    { width: 183, height: 58, rec: true },
  ])(
    "keeps Find usable beside compact Broadcast in %j (#910)",
    async ({ width, height, rec, last, density, hits = 2 }) => {
      const { app } = await opened();
      await split(app, "row");
      const ids = paneIds(tab(app).root);
      const left = ids[0]!;
      app.workspace.focusPane(left);
      const pane = section(left);
      const controller = app.workspace.terminal(left)!;
      const term = controller.terminal;
      const controls = pane.querySelector("[data-pane-controls]")!;
      const broadcast = app.terminalInput.broadcast;
      if (density) {
        document.documentElement.setAttribute("data-density", density);
        onTestFinished(() => document.documentElement.removeAttribute("data-density"));
      }
      broadcast.set(ids);
      if (rec) controller.setRecording(activeRecording);
      await document.fonts.ready;
      pane.style.width = width + "px";
      pane.style.height = (height === 111 ? 112 : height) + "px";
      await userEvent.hover(pane);
      const screen = pane.querySelector(".xterm-screen")!;
      await vi.waitFor(() => {
        expect(screen.getBoundingClientRect().width).toBeLessThan(width);
        expect(screen.getBoundingClientRect().height).toBeLessThanOrEqual(height);
      });
      const grid = gridOf(app, left);
      // Ten hits fill the end of one row in adjacent cells, the last one
      // under the pane buttons. Spaced out they take 19 columns, and a
      // 176 px pane gets 18 where glyph advances round to whole pixels
      // (Chromium on Linux) but 19 where they don't.
      const step = hits > 2 ? 1 : 2;
      const first = last ? term.cols - 1 : hits > 2 ? term.cols - hits : 0;
      const output = " ".repeat(first) + (last ? "Q" : "Q".padEnd(step).repeat(hits).trimEnd());
      expect(output.length).toBeLessThanOrEqual(term.cols);
      await new Promise<void>((done) => term.write("\u001bc" + output, done));
      const drawn = vi.spyOn(term, "registerDecoration");
      const active = getComputedStyle(term.element!)
        .getPropertyValue("--terminal-find-active")
        .trim();
      const overlays = (live: boolean) => {
        const badges = [...pane.querySelectorAll(".broadcast-live, [data-recording]")];
        expect(badges).toHaveLength(Number(live) + Number(rec));
        expect(pane.querySelector(".broadcast-live")?.textContent).toBe(
          live ? "Broadcast" : undefined,
        );
        for (const button of controls.querySelectorAll("button"))
          expect(buttonAtCenter(button)).toBe(button);
        return [controls, ...badges];
      };
      const check = (column: number, live = true) =>
        vi.waitFor(() => {
          const bar = pane.querySelector(".tm-find")!;
          const field = bar.querySelector("input")!;
          const count = bar.querySelector(".tm-find-count")!;
          const label = last ? "1 of 1" : `${(column - first) / step + 1} of ${hits}`;
          expect([count.textContent, bar.querySelector("output")?.textContent]).toEqual([
            label,
            label,
          ]);
          expect(document.activeElement).toBe(field);
          const index = drawn.mock.calls.findIndex(
            ([d]) => !d.marker.isDisposed && d.backgroundColor === active,
          );
          expect(drawn.mock.calls[index]?.[0]).toMatchObject({
            x: column,
            width: 1,
            marker: { line: 0 },
          });
          const paint = drawn.mock.results[index]?.value?.element;
          if (!paint) throw new Error("Waiting for the active cell");
          const cells = screen.getBoundingClientRect();
          expect(term.buffer.active.getLine(0)?.getCell(column)?.getChars()).toBe("Q");
          expect(paint.getBoundingClientRect().left).toBeCloseTo(
            cells.left + column * controller.cellSize().width,
            0,
          );
          expect(paint.getBoundingClientRect().top).toBeCloseTo(cells.top, 0);
          expect(pane.querySelector(".terminal-host")!.contains(atCenter(paint))).toBe(true);
          expect(
            bar.getBoundingClientRect().left - pane.getBoundingClientRect().left,
          ).toBeGreaterThanOrEqual(0);
          expect(atCenter(field)).toBe(field);
          expect(field.clientWidth).toBeGreaterThanOrEqual(16);
          expect(count.contains(atCenter(count))).toBe(true);
          expect(count.getBoundingClientRect().bottom).toBeLessThanOrEqual(
            bar.getBoundingClientRect().bottom,
          );
          const text = count.querySelector("span")!;
          expect(text.scrollWidth).toBeLessThanOrEqual(text.clientWidth);
          // In less than a row plus one button, even flush with the bottom
          // the buttons clip the last pixels. The center must still be clear.
          const fits =
            paint.getBoundingClientRect().bottom + controls.getBoundingClientRect().height <=
            pane.getBoundingClientRect().bottom;
          checkOverlays(pane, [...overlays(live), bar, ...(!last || fits ? [paint] : [])]);
          expect(
            !last ||
              fits ||
              controls.getBoundingClientRect().bottom === pane.getBoundingClientRect().bottom,
          ).toBe(true);
        });

      // Only the badge changes sides at 7rem. The xterm grid stays the same.
      const resize = async (pixels: number) => {
        pane.style.height = pixels + "px";
        await vi.waitFor(() =>
          expect(pane.querySelector<HTMLElement>(".broadcast-live")!.offsetLeft === 4).toBe(
            pixels === 111,
          ),
        );
        await check(first);
        expect(gridOf(app, left)).toEqual(grid);
      };
      controller.find.open("Q");
      await check(first);
      if (height === 111) await resize(111);
      const previous = pane.querySelector<HTMLButtonElement>(
        'button[aria-label="Previous match"]',
      )!;
      const navigate = async () => {
        await userEvent.keyboard("{F3}");
        await check(last ? first : first + step);
        await userEvent.click(previous);
        await check(first);
      };
      const sameGrid = () => vi.waitFor(() => expect(gridOf(app, left)).toEqual(grid));
      if (hits === 10) {
        const lastHit = first + (hits - 1) * step;
        await userEvent.keyboard("{Shift>}{F3}{/Shift}");
        await check(lastHit);
        await userEvent.click(previous);
        await check(lastHit - step);
        await userEvent.keyboard("{F3}");
        await check(lastHit);
        await userEvent.keyboard("{F3}");
        await check(first);
      } else if (width === 183 || width === 168) {
        // At 184 px the normal Broadcast label changes without a grid resize.
        const resizeWidth = async (pixels: number) => {
          pane.style.width = pixels + "px";
          await new Promise<void>((done) =>
            requestAnimationFrame(() => requestAnimationFrame(() => done())),
          );
          if (pixels === 184 || width === 168) await sameGrid();
          await check(first);
          await navigate();
        };
        const widths = width === 168 ? [167, 166, 167, 168] : [184, 192, 256, 192, 184, 183];
        // oxlint-disable-next-line no-await-in-loop -- the same pane shrinks and grows again
        for (const pixels of widths) await resizeWidth(pixels);
      } else {
        await navigate();
      }
      broadcast.clear();
      await check(first, false);
      broadcast.set(ids);
      await check(first);
      if (height === 111) {
        await resize(112);
        await navigate();
      }
      const buttons = pane.querySelectorAll(".tm-find button");
      expect(buttons).toHaveLength(6);
      for (const button of buttons) {
        // oxlint-disable-next-line no-await-in-loop -- Tab scrolls each successive control into view
        await userEvent.keyboard("{Tab}");
        expect(document.activeElement).toBe(button);
        expect(buttonAtCenter(button)).toBe(button);
      }
      // Leave the button tooltip before asking Escape to close Find.
      await userEvent.click(pane.querySelector<HTMLInputElement>(".tm-find-input")!);
      await vi.waitFor(() => expect(document.querySelector('[role="tooltip"]')).toBeNull());
      await userEvent.keyboard("{Escape}");
      await vi.waitFor(() => {
        expect(pane.querySelector(".tm-find")).toBeNull();
        expect(document.activeElement).toBe(term.textarea);
        checkOverlays(pane, overlays(true));
      });
    },
  );

  it("keeps a short receiving pane's broadcast indicator clear of its controls (#921)", async () => {
    const { app } = await opened();
    app.windowLayout.setSidebarForm("rail");
    await split(app, "row");
    await split(app, "row");
    app.workspace.focusPane(paneIds(tab(app).root)[0]!);
    await split(app, "column");
    await split(app, "column");
    const ids = paneIds(tab(app).root);
    expect(ids).toHaveLength(5);
    app.terminalInput.broadcast.set(ids);
    const pane = section(ids[0]!);
    await document.fonts.ready;
    container().style.width = "760px";
    container().style.height = "332px";
    const resize = async (direction: "row" | "column", keys: string) => {
      const separator = container().querySelector<HTMLElement>(
        `[role="separator"][aria-label="${SEPARATOR_LABEL[direction]}"]`,
      )!;
      await expect
        .poll(() => separator.getAttribute("aria-valuemin"))
        .toBe(fallbackMinimum(3).slice(0, -1));
      separator.focus();
      await userEvent.keyboard(keys);
    };
    await resize("row", "{Home}{ArrowRight}{ArrowRight}{ArrowRight}");
    await resize("column", "{Home}{ArrowDown}{ArrowDown}");
    const box = pane.getBoundingClientRect();
    expect(box.width).toBeGreaterThan(160);
    expect(box.width).toBeLessThan(192);
    expect(box.height).toBeGreaterThan(54);
    expect(box.height).toBeLessThan(60);
    const status = pane.querySelector<HTMLElement>('[data-testid="broadcast-badge"]')!;
    await expect.element(status).toBeVisible();
    const badge = status.getBoundingClientRect();
    const controls = pane.querySelector("[data-pane-controls]")!.getBoundingClientRect();
    expect(badge.left).toBeGreaterThanOrEqual(box.left);
    expect(badge.right).toBeLessThanOrEqual(box.right);
    expect(badge.top).toBeGreaterThanOrEqual(box.top);
    expect(badge.bottom).toBeLessThanOrEqual(box.bottom);
    expect(badge.right <= controls.left || badge.top >= controls.bottom).toBe(true);
    expect(status.textContent).toBe("Broadcast");
    await expect.element(status.querySelector("svg")!).toBeVisible();

    // At both 8% minimums the controls can fill the entire row.
    await resize("row", "{Home}");
    await resize("column", "{Home}");
    const tiny = pane.getBoundingClientRect();
    expect(tiny.width).toBeLessThan(62);
    expect(tiny.height).toBeLessThan(28);
    const mark = status.getBoundingClientRect();
    expect(mark.width).toBeGreaterThanOrEqual(12);
    expect(mark.height).toBeGreaterThanOrEqual(3);
    expect(mark.left).toBeGreaterThanOrEqual(tiny.left);
    expect(mark.right).toBeLessThanOrEqual(tiny.right);
    expect(mark.bottom).toBeLessThanOrEqual(
      pane.querySelector("[data-pane-controls]")!.getBoundingClientRect().top,
    );
    expect(mark.top).toBeGreaterThanOrEqual(tiny.top);
    expect(mark.bottom).toBeLessThanOrEqual(tiny.bottom);

    const chrome = cdp();
    try {
      await chrome.send("Emulation.setTouchEmulationEnabled", { enabled: true });
      await expect.poll(() => matchMedia("(pointer: coarse)").matches).toBe(true);
      // Keep the 8% column and give the first row 18% of 284 px.
      container().style.height = "292px";
      await expect.poll(() => container().clientHeight).toBe(292);
      await resize("column", "{Home}{ArrowDown}{ArrowDown}");
      const touchPane = pane.getBoundingClientRect();
      const bar = pane.querySelector("[data-pane-controls]")!.getBoundingClientRect();
      expect(touchPane.width).toBeCloseTo(60, 0);
      expect(touchPane.height).toBeCloseTo(51, 0);
      expect(bar.height).toBeGreaterThanOrEqual(40);
      expect(bar.left).toBeLessThan(touchPane.left);
      const live = status.getBoundingClientRect();
      expect(live.width).toBeGreaterThanOrEqual(12);
      expect(live.height).toBeGreaterThanOrEqual(3);
      expect(live.left).toBeGreaterThanOrEqual(touchPane.left);
      expect(live.right).toBeLessThanOrEqual(touchPane.right);
      expect(live.top).toBeGreaterThanOrEqual(touchPane.top);
      expect(live.bottom).toBeLessThanOrEqual(bar.top);
    } finally {
      await chrome.send("Emulation.setTouchEmulationEnabled", { enabled: false });
    }
  });

  it("keeps the active broadcast status on a pane resized to the fallback minimum (#921)", async () => {
    const { app } = await opened();
    app.windowLayout.setSidebarForm("rail");
    await split(app, "row");
    await split(app, "row");
    const ids = paneIds(tab(app).root);
    expect(ids).toHaveLength(3);
    app.terminalInput.broadcast.set(ids);
    const pane = section(ids[0]!);
    await document.fonts.ready;
    container().style.width = "760px";
    await expect.poll(() => container().clientWidth).toBe(760);
    const separator = container().querySelector<HTMLElement>('[role="separator"]')!;
    await expect
      .poll(() => separator.getAttribute("aria-valuemin"))
      .toBe(fallbackMinimum(3).slice(0, -1));
    separator.focus();
    await userEvent.keyboard("{Home}");
    await expect.poll(() => pane.getBoundingClientRect().width).toBeLessThan(62);
    const label = pane.querySelector<HTMLElement>('[data-testid="broadcast-badge"]')!;
    await expect.element(label).toBeVisible();
    const box = pane.getBoundingClientRect();
    const badge = label.getBoundingClientRect();
    await expect.element(label.querySelector("svg")!).toBeVisible();
    expect(badge.top).toBeGreaterThanOrEqual(
      pane.querySelector("[data-pane-controls]")!.getBoundingClientRect().bottom,
    );
    expect(badge.bottom).toBeLessThanOrEqual(box.bottom);
    expect(badge.left).toBeGreaterThanOrEqual(box.left);
    expect(badge.right).toBeLessThanOrEqual(box.right);
    expect(label.scrollWidth).toBeLessThanOrEqual(label.clientWidth);
    expect(label.textContent).toBe("Broadcast");
  });

  it.each([404, 760])(
    "keeps broadcast status clear of pane controls at %ipx (#921)",
    async (width) => {
      const { app } = await opened();
      await split(app, "column");
      const [left, right] = paneIds(tab(app).root);
      const pane = section(right!);
      container().style.width = width + "px";
      app.terminalInput.broadcast.set([left!, right!]);
      await document.fonts.ready;
      await expect.poll(() => pane.getBoundingClientRect().width).toBe(width);

      async function checkStatus(caption: string, action: string, extra: Element[] = []) {
        const status = pane.querySelector<HTMLElement>('[data-testid="broadcast-badge"]')!;
        const controls = pane.querySelector<HTMLElement>("[data-pane-controls]")!;
        await expect.element(status).toBeVisible();
        expect(status.textContent).toBe(caption);
        expect(status.querySelector("svg")?.getBoundingClientRect().width ?? 0).toBe(0);
        await userEvent.hover(pane);
        await vi.waitFor(() => expect(getComputedStyle(controls).pointerEvents).toBe("auto"));
        const buttons = Array.from(controls.querySelectorAll("button"));
        expect(buttons.map((b) => b.getAttribute("aria-label"))).toEqual([action, "Close pane"]);
        const box = pane.getBoundingClientRect();
        const label = status.getBoundingClientRect();
        expect(label.left).toBeGreaterThanOrEqual(box.left);
        expect(label.right).toBeLessThanOrEqual(box.right);
        expect(label.top).toBeGreaterThanOrEqual(box.top);
        expect(label.bottom).toBeLessThanOrEqual(box.bottom);
        expect(status.scrollWidth).toBeLessThanOrEqual(status.clientWidth);
        for (const button of [...buttons, ...extra]) {
          const other = button.getBoundingClientRect();
          expect(buttonAtCenter(button)).toBe(button);
          expect(
            label.right <= other.left ||
              label.left >= other.right ||
              label.top >= other.bottom ||
              label.bottom <= other.top,
          ).toBe(true);
        }
      }

      app.workspace.terminal(right!)!.setRecording(activeRecording);
      const rec = page.getByTestId("recording-status");
      await expect.element(rec).toBeVisible();
      const checkBadges = () => {
        const badge = pane.querySelector('[data-testid="broadcast-badge"]')!;
        checkOverlays(pane, [badge, rec.element()]);
        for (const item of [badge, rec.element()]) {
          expect(item.getBoundingClientRect().height).toBe(18);
        }
      };
      await checkStatus("Broadcast", "Maximize pane");
      checkBadges();
      app.tabs.toggleMaximize();
      await expect.poll(() => pane.dataset["maximized"]).toBe("true");
      app.workspace.terminal(left!)!.terminal.write("\u0007");
      const alert = page.getByRole("button", { name: hiddenLabel("waiting", 1) });
      await expect.element(alert).toBeVisible();
      await checkStatus("Broadcast paused", "Restore panes", [alert.element()]);
      expect(alert.element().getBoundingClientRect().height).toBe(18);
      checkBadges();
    },
  );

  it("types into the shown pane only while broadcasting", async () => {
    const { app, sessions, left, right } = await maximisedSplit();
    app.windowLayout.setSidebarForm("rail");
    app.terminalInput.broadcast.set([left, right]);
    app.tabs.toggleMaximize();
    await expect
      .poll(() => section(right).querySelector('[data-testid="broadcast-badge"]')?.textContent)
      .toBe("Broadcast paused");
    const hidden = sessions.writes.get(app.workspace.terminal(left)!.sessionId!)!;
    const before = hidden.length;
    await userEvent.keyboard("ls");
    await expect
      .poll(() => sessions.writes.get(app.workspace.terminal(right)!.sessionId!)!.join(""))
      .toContain("ls");
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(hidden.slice(before).join("")).not.toContain("l");

    app.tabs.toggleMaximize();
    await expect
      .poll(() => section(right).querySelector('[data-testid="broadcast-badge"]')?.textContent)
      .toBe("Broadcast");
    // The hidden pane missed what was typed: the restore says so, once.
    const resumed = toast("Broadcast resumed. Input lines differ in 1 pane");
    await expect.element(resumed).toBeVisible();
    expect(resumed.elements()).toHaveLength(1);
  });

  it("says nothing on restore when nothing was typed while broadcast paused", async () => {
    const { app, left, right } = await maximisedSplit();
    app.terminalInput.broadcast.set([left, right]);
    app.tabs.toggleMaximize();
    app.tabs.toggleMaximize();
    await new Promise(requestAnimationFrame);
    expect(page.getByRole("status").elements()).toHaveLength(0);
  });

  it("stops watching the hidden panes, so a bell there shows on the shown pane", async () => {
    const { app, left } = await maximisedSplit();
    app.tabs.toggleMaximize();
    const hidden = app.workspace.terminal(left)!;
    hidden.terminal.write("\u0007");
    await expect.poll(() => hidden.getActivity()).toBe("waiting");
    const mark = page.getByRole("button", { name: hiddenLabel("waiting", 1) });
    await expect.element(mark).toBeVisible();
    expect(mark.element().textContent).toBe("1 hidden pane needs you");
    // Pressing it shows every pane, and seeing the pane clears its mark.
    await mark.click();
    expect(app.getState().maximized).toBeUndefined();
    await expect.poll(() => hidden.getActivity()).toBe("idle");
    expect(document.querySelector("[data-hidden-mark]")).toBeNull();
  });

  it("stops the find of a hidden pane until the panes show again", async () => {
    const { app, left, right } = await maximisedSplit();
    const hidden = app.workspace.terminal(left)!;
    const write = (text: string) => new Promise<void>((done) => hidden.terminal.write(text, done));
    await write("hit\r\n");
    hidden.find.open("hit");
    await expect.poll(() => hidden.find.state.count).toBe(1);
    // The bar took the focus to its pane: the other one is the one to fill the tab.
    app.workspace.focusPane(right);
    app.tabs.toggleMaximize();
    await expect.poll(() => section(left).hasAttribute("inert")).toBe(true);
    // Its highlights go with it, and output finds nothing new.
    expect(hidden.find.held).toBe(0);
    await write("hit again\r\n");
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(hidden.find.state.count).toBe(1);
    app.tabs.toggleMaximize();
    await expect.poll(() => hidden.find.state.count).toBe(2);
  });

  it("keeps both copy targets clear when a hidden pane rings during paused broadcast (#899)", async () => {
    const { app, left, right } = await maximisedSplit();
    app.terminalInput.broadcast.set([left, right]);
    app.tabs.toggleMaximize();
    const pane = section(right);
    const grid = pane.querySelector(".xterm-screen")!;
    const controller = app.workspace.terminal(right)!;
    await document.fonts.ready;
    container().style.width = "404px";
    await expect
      .poll(() => pane.querySelector('[data-testid="broadcast-badge"]')?.textContent)
      .toBe("Broadcast paused");
    await vi.waitFor(() =>
      expect(Math.abs(404 - grid.getBoundingClientRect().width)).toBeLessThan(55),
    );
    const prompt = "\u001b]133;A\u0007$ \u001b]133;B\u0007";
    await new Promise<void>((done) =>
      controller.terminal.write(
        "\u001bc" +
          prompt +
          "echo report\r\n\u001b]133;C\u0007report\r\n\u001b]133;D;0\u0007" +
          prompt,
        done,
      ),
    );
    const cells = grid.getBoundingClientRect();
    grid.dispatchEvent(
      new PointerEvent("pointermove", {
        bubbles: true,
        clientX: cells.left + 5,
        clientY: cells.top + controller.cellSize().height / 2,
      }),
    );
    const toolbar = page.getByRole("toolbar", { name: /^Command/u });
    await expect.element(toolbar).toBeVisible();
    app.workspace.terminal(left)!.terminal.write("\u0007");
    const mark = page.getByRole("button", { name: hiddenLabel("waiting", 1) });
    await expect.element(mark).toBeVisible();
    const badge = mark.element().getBoundingClientRect();
    await vi.waitFor(() => {
      const box = toolbar.element().getBoundingClientRect();
      expect(box.right <= badge.left || box.left >= badge.right || box.top >= badge.bottom).toBe(
        true,
      );
    });
    await hoverCopy(toolbar, "Copy command");
    await hoverCopy(toolbar, "Copy output");
    await mark.click();
    expect(app.getState().maximized).toBeUndefined();
  });

  it("counts new output in hidden panes apart from what needs the user", () => {
    expect(hiddenLabel("unread", 2)).toBe("New output in 2 hidden panes");
    expect(hiddenLabel("error", 2)).toBe("2 hidden panes need you");
  });

  it("shows every pane when a hidden one asks to paste", async () => {
    const { app, live } = await prodSplit();
    app.tabs.toggleMaximize();
    expect(app.getState().maximized).toBe(tab(app).id);
    await expect.poll(() => section(live).hasAttribute("inert")).toBe(true);
    // The hidden pane gets a multi-line paste, as a broadcast would type it.
    app.workspace.terminal(live)!.type("echo a\necho b\n", { paste: true });
    await expect.poll(() => app.getState().maximized).toBeUndefined();
    // The question is a modal over the app, named for the pane's host.
    const dialog = document.querySelector<HTMLElement>(
      '[role="dialog"] [data-testid="paste-dialog"]',
    );
    expect(dialog).not.toBeNull();
    await expect.element(dialog!).toBeVisible();
    expect(section(live).hasAttribute("inert")).toBe(false);
  });

  it("does not hide a pane that waits for an answer", async () => {
    const { app, live } = await prodSplit();
    const [, local] = paneIds(tab(app).root);
    app.workspace.terminal(live)!.type("echo a\necho b\n", { paste: true });
    await expect.poll(() => app.workspace.terminal(live)!.getPasteRequest()).toBeDefined();
    // The question took focus; the user goes back to the local pane and maximises it.
    app.workspace.focusPane(local!);
    app.tabs.toggleMaximize();
    expect(app.getState().maximized).toBeUndefined();
    await expect.element(toast("Another pane in this tab is waiting for an answer")).toBeVisible();
  });

  it("keeps the tab marked as production while the production pane is hidden", async () => {
    const { app, live } = await prodSplit();
    app.tabs.toggleMaximize();
    await expect.poll(() => section(live).hasAttribute("inert")).toBe(true);
    const wrap = document.querySelector<HTMLElement>(`[data-tab-wrap="${tab(app).id}"]`)!;
    expect(wrap.dataset["prodHost"]).toBe("true");
  });
});

/** Where the paste question open now says the paste lands, or undefined. */
const question = () =>
  document.querySelector<HTMLElement>('[role="dialog"] [data-testid="paste-target"]')
    ?.textContent ?? undefined;

/**
 * Pastes two lines into `paneId`, as a broadcast would, reads the line that
 * names where they land, and cancels it.
 */
async function asked(app: Workbench, paneId: string) {
  app.workspace.terminal(paneId)!.type("echo a\necho b\n", { paste: true });
  await expect.poll(question).toContain("Target:");
  const text = question()!;
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect.poll(question).toBeUndefined();
  return text;
}

describe("the paste question in a split", () => {
  it("names the project of the pane that asks, never the tab's", async () => {
    const vault = sharedFakeVault();
    if (!vault.unlocked()) await vault.create("correct horse");
    const hosts = fakeHosts();
    // The fake signs both in to vault.test with the shared vault.
    await hosts.saveHost({ label: "live", address: "vault.test", tags: ["prod"] });
    await hosts.saveHost({ label: "edge", address: "vault.test", tags: ["prod"] });
    const saved = (await hosts.list()).hosts;
    const live = saved.find((h) => h.label === "live")!;
    const edge = saved.find((h) => h.label === "edge")!;
    const projects = fakeProjects({
      home: "/home/me",
      hosts: () => [live.id, edge.id],
      folders: [
        { host: null, path: "/home/me" },
        { host: live.id, path: "/srv/app" },
        { host: edge.id, path: "/srv/edge" },
      ],
    });
    await projects.add({ host: live.id, path: "/srv/app", name: "app" });
    await projects.add({ host: edge.id, path: "/srv/edge", name: "edge-app" });
    const app = new Workbench({
      sessions: fakeSessionsOver(projects),
      projects,
      hosts,
      vault: fakeVault(),
      userAgent: "test",
      storage: localStorage,
      root: document.documentElement,
      clipboard: undefined,
    });
    shells.push(app);
    await app.hosts.load();
    await app.projects.load();
    const project = app.projects.getSnapshot().projects.find((p) => p.name === "app")!;
    const edgeHost = app.hosts.getSnapshot().view.hosts.find((h) => h.id === edge.id)!;
    // A tab in live's project "app", split with a session on edge, which
    // has its own project "edge-app" but no tab placed there.
    expect(app.tabs.newTerminalIn(project).ok).toBe(true);
    await render(
      <div style={{ width: 1400, height: 700 }}>
        <Root shell={app} />
      </div>,
    );
    await running(app);
    const [first] = paneIds(tab(app).root);
    const status = page.getByRole("contentinfo", { name: "Status bar" });
    await expect.element(status.getByText("live", { exact: true })).toBeVisible();
    await expect.element(status.getByText("app", { exact: true })).toBeVisible();
    app.workspace.split("row", {
      kind: "host",
      hostId: edgeHost.id,
      label: edgeHost.label,
      target: edgeHost.target!,
    });
    await running(app);
    const second = paneIds(tab(app).root).find((id) => id !== first)!;
    await expect.element(status.getByText("edge", { exact: true })).toBeVisible();
    await expect.element(status.getByText("app", { exact: true })).not.toBeInTheDocument();

    const onLive = await asked(app, first!);
    expect(onLive).toContain("Target: live / /srv/app");
    const onEdge = await asked(app, second);
    // edge's session runs in no project of this tab: no folder is named.
    expect(onEdge).toContain("Target: edge");
    expect(onEdge).not.toContain("/srv/app");
  });

  it("names no folder for a production pane in a tab of This computer", async () => {
    const { app, live } = await prodSplit();
    const text = await asked(app, live);
    expect(text).toContain("Target: live");
    expect(text).not.toContain("/home/me");
  });
});

describe("the split ratios in state.db", () => {
  it("follow splits and closes, and come back at launch", async () => {
    const store = fakeWorkspace({ storage: localStorage });
    const { app } = setup();
    await app.projects.load();
    await app.savedWorkspaces.restoreWorkspace(store);
    await render(
      <div style={{ width: 1400, height: 700 }}>
        <Root shell={app} />
      </div>,
    );
    await split(app, "row");
    await split(app, "row");
    const saved = () => {
      const tree = store.saved?.tabs[0]?.tree;
      return tree?.kind === "split" ? tree.sizes : undefined;
    };
    await expect.poll(saved).toEqual([50, 25, 25]);
    app.workspace.closePane(tab(app).focused);
    await expect.poll(saved).toEqual([50, 50]);

    const later = setup().app;
    await later.projects.load();
    await later.savedWorkspaces.restoreWorkspace(fakeWorkspace({ storage: localStorage }));
    expect(sizesOf(later.workspace.getSnapshot().tabs[0]!.root)).toEqual([50, 50]);
  });

  it("are kept per tab and restored at launch, without the maximised pane", async () => {
    const store = fakeWorkspace({ storage: localStorage });
    const { app } = setup();
    await app.projects.load();
    await app.savedWorkspaces.restoreWorkspace(store);
    expect(app.tabs.splitPane("row").ok).toBe(true);
    await render(
      <div style={{ width: 1400, height: 700 }}>
        <Root shell={app} />
      </div>,
    );
    await running(app);
    focusOn(page.getByRole("separator", { name: SEPARATOR_LABEL.row }));
    await userEvent.keyboard("{ArrowLeft}{ArrowLeft}{ArrowLeft}");
    app.tabs.toggleMaximize();
    await expect
      .poll(() => {
        const tree = store.saved?.tabs[0]?.tree;
        return tree?.kind === "split" ? tree.sizes : undefined;
      })
      .toEqual([35, 65]);
    // The second tab keeps its own layout.
    const home = app.projects.getSnapshot().projects.find((p) => p.id === "home")!;
    app.tabs.newTerminalIn(home);
    await expect.poll(() => store.saved?.tabs.map((t) => t.tree.kind)).toEqual(["split", "pane"]);

    const later = setup().app;
    await later.projects.load();
    await later.savedWorkspaces.restoreWorkspace(fakeWorkspace({ storage: localStorage }));
    const [first, second] = later.workspace.getSnapshot().tabs;
    expect(sizesOf(first!.root)).toEqual([35, 65]);
    expect(second!.root.kind).toBe("pane");
    expect(later.getState().maximized).toBeUndefined();
  });
});

/**
 * The project "api", not Home, picked with its last tab closed: a tab that
 * opened in Home or nowhere would show.
 */
async function empty() {
  const made = setup(undefined, ["/work/api"]);
  const { added } = await made.projects.add({ path: "/work/api", name: "api" });
  await made.app.projects.load();
  const api = made.app.projects.getSnapshot().projects.find((p) => p.id === added.id)!;
  made.app.tabs.newTerminalIn(api);
  await render(
    <div style={{ width: 1400, height: 700 }}>
      <Root shell={made.app} />
    </div>,
  );
  made.app.workspace.closeTab(tab(made.app).id);
  expect(made.app.getState().pickedProject).toBe(api.id);
  return { ...made, api };
}

describe("a project with no tab", () => {
  it("shows its name, its folder and host, and both ways to open a tab", async () => {
    await empty();
    const state = page.getByRole("region", { name: "No open tabs in api" });
    await expect.element(state.getByText("No open tabs in api")).toBeVisible();
    await expect.element(state.getByText("/work/api on This computer")).toBeVisible();
    const buttons = state
      .getByRole("button")
      .elements()
      .map((b) => b.textContent);
    expect(buttons).toEqual(["Open terminal", "New tab…"]);
    // One row, the same size.
    const [open, more] = state.getByRole("button").elements();
    const a = open!.getBoundingClientRect();
    const b = more!.getBoundingClientRect();
    expect(b.top).toBe(a.top);
    expect(b.width).toBe(a.width);
    expect(b.height).toBe(a.height);
  });

  it("opens a terminal from the keyboard with Open terminal", async () => {
    const { app, api } = await empty();
    const state = page.getByRole("region", { name: "No open tabs in api" });
    focusOn(state.getByRole("button", { name: "Open terminal" }));
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => app.workspace.activeTab?.project).toBe(api.id);
    expect(app.workspace.activeTab?.host).toBeNull();
    expect(app.workspace.getSnapshot().tabs).toHaveLength(1);
  });

  it("opens the launcher for the project from the keyboard with New tab…, reached by Tab", async () => {
    const { app } = await empty();
    const state = page.getByRole("region", { name: "No open tabs in api" });
    focusOn(state.getByRole("button", { name: "Open terminal" }));
    await userEvent.tab();
    expect(document.activeElement).toBe(state.getByRole("button", { name: "New tab…" }).element());
    await userEvent.keyboard(" ");
    await expect.element(page.getByRole("menu", { name: /new tab/i })).toBeVisible();
    expect(app.workspace.getSnapshot().tabs).toHaveLength(0);
  });
});

describe("panes under a view", () => {
  it("stop their find while covered, and find again when shown", async () => {
    const { app } = setup();
    const made = findsHere;
    await app.projects.load();
    const home = app.projects.getSnapshot().projects.find((p) => p.id === "home")!;
    expect(app.tabs.newTerminalIn(home).ok).toBe(true);
    const shown = (covered: boolean) => (
      <div style={{ width: 900, height: 500 }}>
        <PaneTree workspace={app.workspace} tab={tab(app)} shell={app} covered={covered} />
      </div>
    );
    const view = await render(shown(false));
    await running(app);
    const controller = app.workspace.terminal(tab(app).focused)!;
    const write = (text: string) =>
      new Promise<void>((done) => controller.terminal.write(text, done));
    await write("hit\r\n");
    controller.find.open("hit");
    await expect.poll(() => controller.find.state.count).toBe(1);
    // The workbench's runner searched, not a worker of the pane's own.
    expect(findsHere).toBeGreaterThan(made);
    await expect.poll(() => controller.find.held).toBe(1);
    await view.rerender(shown(true));
    expect(controller.find.held).toBe(0);
    await write("hit again\r\n");
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(controller.find.state.count).toBe(1);
    await view.rerender(shown(false));
    await expect.poll(() => controller.find.state.count).toBe(2);
  });
});
