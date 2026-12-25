// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { type Locator, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { TooltipLayer } from "@/design/Tooltip.tsx";
import type {
  GridSize,
  SessionClient,
  SessionEvents,
  SessionSpec,
  TerminalSession,
} from "@/ipc/index.ts";
// The app's styles, so the pane has the size it has in the app.
import "@/app/styles.css";

import { TerminalController } from "./controller.ts";
import { TerminalView } from "./TerminalView.tsx";

/** One session the test answers for the shell. */
class FakeSessions implements SessionClient {
  events: SessionEvents | undefined;
  session = {
    id: "1",
    write: vi.fn<TerminalSession["write"]>(async () => {}),
    writeBytes: vi.fn<TerminalSession["writeBytes"]>(async () => {}),
    resize: vi.fn<TerminalSession["resize"]>(async () => {}),
    acknowledge: vi.fn<TerminalSession["acknowledge"]>(async () => {}),
    close: vi.fn<TerminalSession["close"]>(async () => {}),
  } satisfies TerminalSession;

  open(_spec: SessionSpec, _size: GridSize, events: SessionEvents): Promise<TerminalSession> {
    this.events = events;
    return Promise.resolve(this.session);
  }
}

const SSH: SessionSpec = {
  kind: "host",
  hostId: "db.example",
  label: "db.example",
  target: {
    destination: { user: "ops", host: "db.example", port: 22 },
    route: { kind: "direct" },
  },
};
const PROMPT = "\u001b]7;file://db.example/srv/app\u001b\\\u001b]133;A\u0007$ \u001b]133;B\u0007";

const controllers: TerminalController[] = [];
afterEach(() => {
  for (const controller of controllers.splice(0)) controller.dispose();
});

async function pane(
  spec: SessionSpec = SSH,
  options: ConstructorParameters<typeof TerminalController>[1] = {},
) {
  const sessions = new FakeSessions();
  const copied: string[] = [];
  const controller = new TerminalController(sessions, {
    ...options,
    spec,
    writeBlockText: async (text) => {
      copied.push(text);
    },
  });
  controllers.push(controller);
  const screen = await render(
    <TerminalView controller={controller} className="h-[400px] w-[700px]" />,
  );
  await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
  const show = async (text: string) => {
    sessions.events?.onOutput(new TextEncoder().encode(text));
    await new Promise<void>((done) => controller.terminal.write("", done));
  };
  return { controller, screen, show, copied };
}

describe("a shell pane", () => {
  it("focuses the terminal on a click in the pane's padding, outside its cells", async () => {
    const { screen } = await pane();
    const host = screen.container.querySelector<HTMLElement>('[data-testid="terminal-host"]')!;
    const box = host.getBoundingClientRect();
    host.dispatchEvent(
      new MouseEvent("mouseup", {
        bubbles: true,
        button: 0,
        clientX: box.left + 2,
        clientY: box.top + 2,
      }),
    );
    expect(document.activeElement?.closest(".xterm")).not.toBeNull();
  });
});

describe("a command's block", () => {
  const longFolder = "/srv/" + "a-project-with-a-long-directory-name/".repeat(8) + "work";

  function expectClearActions(
    bar: Locator,
    controller: TerminalController,
    cells: DOMRect,
    bounds: DOMRect,
    folder: string,
  ) {
    const { terminal } = controller;
    const buffer = terminal.buffer.active;
    const cell = controller.cellSize();
    const gutter = bounds.left >= cells.right - 0.5;
    const barRow = Math.round((bounds.top - cells.top) / cell.height);
    expect(bounds.top).toBeGreaterThanOrEqual(cells.top - 0.5);
    expect(bounds.bottom).toBeLessThanOrEqual(cells.bottom + 0.5);
    expect(bounds.bottom).toBeLessThanOrEqual(
      cells.top + (barRow + (gutter ? 2 : 1)) * cell.height + 0.5,
    );
    const boxes = [bounds];
    for (const name of ["Copy command", "Copy output"]) {
      const button = bar.getByRole("button", { name }).element();
      const box = button.getBoundingClientRect();
      boxes.push(box);
      expect(box.left).toBeGreaterThanOrEqual(bounds.left);
      expect(box.right).toBeLessThanOrEqual(bounds.right);
      expect(box.top).toBeGreaterThanOrEqual(bounds.top);
      expect(box.bottom).toBeLessThanOrEqual(bounds.bottom);
      expect(
        document
          .elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
          ?.closest("button"),
      ).toBe(button);
    }
    // Check the actual viewport, including any other commands, wraps and the live cursor.
    for (let row = 0; row < terminal.rows; row++) {
      const y = cells.top + row * cell.height;
      const line = buffer.getLine(buffer.viewportY + row)!;
      let end = 0;
      for (let col = 0; col < terminal.cols; col++) {
        const glyph = line.getCell(col)!;
        if (glyph.getChars()) end = col + glyph.getWidth();
      }
      if (buffer.viewportY + row === buffer.baseY + buffer.cursorY) {
        end = Math.max(end, Math.min(terminal.cols, buffer.cursorX + 1));
      }
      for (const box of boxes) {
        if (box.bottom <= y + 0.5 || box.top >= y + cell.height - 0.5) continue;
        expect(box.left).toBeGreaterThanOrEqual(cells.left + end * cell.width - 0.5);
      }
    }
    const label = bar.element().getAttribute("aria-label");
    expect(label).toContain("Command in " + folder + ", ran in");
    expect(label).toContain("exit 7");
    if (gutter) return;
    const path = bar.getByText(folder, { exact: true }).element();
    expect(path.clientWidth === 0 || path.scrollWidth > path.clientWidth).toBe(
      folder === longFolder,
    );
    const exit = bar.getByText("exit 7").element();
    const status = exit.getBoundingClientRect();
    const head = exit.parentElement!.getBoundingClientRect();
    expect(status.width).toBeGreaterThan(0);
    expect(status.left).toBeGreaterThanOrEqual(head.left);
    expect(status.right).toBeLessThanOrEqual(head.right + 0.5);
  }

  const history = {
    width: 240,
    length: "long",
    promptText: "PS_profile> ",
    command: "echo report",
    dense: true,
  };
  const report = {
    width: 320,
    length: "long",
    promptText: "QA_PS_PROFILE> ",
    command: "echo report",
  };
  function expectReportPlacement(
    placement: "command" | "output" | undefined,
    remaining: number,
    barRow: number,
    bounds: DOMRect,
    cells: DOMRect,
  ) {
    const rows = placement === "command" ? [0] : placement === "output" ? [1] : [0, 1];
    expect(remaining).toBeGreaterThan(placement === "command" ? 120 : 0);
    expect(remaining).toBeLessThan(placement === "output" ? 104 : report.width);
    expect(rows).toContain(barRow);
    expect(bounds.left).toBeLessThan(cells.right);
  }

  const cases: Array<{
    width: number;
    length: string;
    promptText: string;
    command: string;
    dense?: boolean;
    typing?: string;
    following?: string;
    sticky?: boolean;
    placement?: "command" | "output";
  }> = [
    { ...history, following: "git status", sticky: false },
    { ...history, following: "git status", sticky: true },
    { ...history, following: "ls -l", sticky: false },
    { ...history, following: "ls -l", sticky: true },
    {
      width: 240,
      length: "long",
      promptText: "PS_local> ",
      command: "echo report",
      dense: true,
      typing: "git status -sb",
    },
    {
      width: 240,
      length: "long",
      promptText: "PS_local> ",
      command: "echo report",
      dense: true,
      typing: "git commit -m " + "x".repeat(30),
    },
    {
      width: 240,
      length: "long",
      promptText: "PS_profile> ",
      command: "echo report",
      dense: true,
      typing: "git status",
    },
    {
      width: 240,
      length: "long",
      promptText: "PS_profile> ",
      command: "echo report",
      dense: true,
      typing: "git",
    },
    { width: 240, length: "long", promptText: "PS_profile> ", command: "echo report", dense: true },
    { width: 240, length: "long", promptText: "C:\\workspace> ", command: "qaf", dense: true },
    { width: 240, length: "long", promptText: "$ ", command: "echo report" },
    report,
    { ...report, placement: "command" },
    { ...report, placement: "output" },
    {
      width: 704,
      length: "long",
      promptText: "QA_PS_PROFILE> ",
      command: "Write-Output OUT_2989bf_powershell",
    },
    { width: 960, length: "long", promptText: "$ ", command: "echo report" },
    { width: 320, length: "short", promptText: "$ ", command: "echo report" },
    { width: 960, length: "short", promptText: "$ ", command: "echo report" },
    { width: 240, length: "long", promptText: "C:\\workspace\\termina> ", command: "qaf" },
    {
      width: 320,
      length: "long",
      promptText: "C:\\workspace\\terminal-project\\> ",
      command: "qaf",
    },
    {
      width: 320,
      length: "long",
      promptText: "QA_PS_PROFILE> ",
      command: 'cmd.exe /d /c "echo FAIL_320 & exit /b 7"',
    },
    {
      width: 240,
      length: "long",
      promptText: "C:\\workspace\\termina> ",
      command: "qaf",
      dense: true,
    },
    {
      width: 320,
      length: "long",
      promptText: "QA_PS_PROFILE> ",
      command: "echo 界界界",
    },
  ];
  it.each(cases)(
    "keeps '$command' at the '$promptText' prompt readable in a $width px pane (#899) case %#",
    async ({
      width,
      length,
      promptText,
      command,
      dense = false,
      typing = "",
      following = "",
      sticky = false,
      placement,
    }) => {
      const folder = length === "long" ? longFolder : "/srv";
      const { screen, controller, show, copied } = await pane();
      const view = screen.getByTestId("terminal-host").element().parentElement!;
      const grid = view.querySelector(".xterm-screen")!;
      await document.fonts.ready;
      // Exercise both sides of the fit boundary in the same 320 px pane.
      // xterm rounds letter spacing in device pixels. Round away from the
      // boundary so fractional font metrics still give distinct layouts.
      if (placement) {
        const current = controller.cellSize().width;
        controller.terminal.options.letterSpacing =
          placement === "command"
            ? Math.floor((7 - current) * window.devicePixelRatio)
            : Math.ceil((8 - current) * window.devicePixelRatio);
      }
      view.style.width = width + "px";
      await vi.waitFor(() =>
        expect(Math.abs(width - grid.getBoundingClientRect().width)).toBeLessThan(55),
      );

      const markedPrompt = prompt(folder).replace("$ ", promptText);
      const cols = controller.terminal.cols;
      const output = dense ? "x".repeat(cols - 1) : "report";
      const before = sticky
        ? PROMPT + "pwd\r\n\u001b]133;C\u0007/srv/app\r\n\u001b]133;D;0\u0007"
        : "";
      const after = following
        ? following + "\r\n\u001b]133;C\u0007ok\r\n\u001b]133;D;0\u0007" + markedPrompt
        : typing;
      await show(
        before +
          markedPrompt +
          command +
          "\r\n\u001b]133;C\u0007" +
          output +
          "\r\n\u001b]133;D;7\u0007" +
          markedPrompt +
          after,
      );
      if (sticky) {
        await show("\r\n".repeat(controller.terminal.rows));
        controller.terminal.scrollToLine(1);
      }
      const header = screen.getByRole("button", { name: /^Scroll to pwd/u });
      await vi.waitFor(() => expect(header.query() !== null).toBe(sticky));
      const cells = grid.getBoundingClientRect();
      const cell = controller.cellSize();
      const hoverRow = sticky ? 2 : 1;
      grid.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          clientX: cells.left + 5,
          clientY: cells.top + cell.height * (hoverRow + 0.5),
        }),
      );
      const bar = screen.getByRole("toolbar", {
        name: "Command in " + folder + ", ran in",
        exact: false,
      });
      await expect.element(bar).toBeVisible();
      const bounds = bar.element().getBoundingClientRect();
      const barRow = Math.round((bounds.top - cells.top) / cell.height);
      expect(barRow).toBeGreaterThanOrEqual(sticky ? 1 : 0);
      if (
        width === report.width &&
        promptText === report.promptText &&
        command === report.command
      ) {
        const end = cells.left + (promptText.length + command.length) * cell.width;
        const remaining = view.getBoundingClientRect().right - end;
        expectReportPlacement(placement, remaining, barRow, bounds, cells);
      }
      expect(bounds.left).toBeGreaterThanOrEqual(view.getBoundingClientRect().left);
      expect(bounds.right).toBeLessThanOrEqual(view.getBoundingClientRect().right);
      expectClearActions(bar, controller, cells, bounds, folder);

      // Approach the label gradually, crossing any rows between the block and its actions.
      const steps = Math.max(following ? 10 : 1, Math.abs(barRow - hoverRow) * 3);
      for (let step = 1; step <= steps; step++) {
        const x = cells.left + 5 + ((bounds.left + 3 - cells.left - 5) * step) / steps;
        const y = cells.top + (hoverRow + 0.5 + ((barRow - hoverRow) * step) / steps) * cell.height;
        document
          .elementFromPoint(x, y)!
          .dispatchEvent(
            new PointerEvent("pointermove", { bubbles: true, clientX: x, clientY: y }),
          );
        // oxlint-disable-next-line no-await-in-loop -- let each pointer move render before the next
        await new Promise<void>((done) =>
          requestAnimationFrame(() => requestAnimationFrame(() => done())),
        );
        expect(bar.query()).not.toBeNull();
      }
      const copyCommand = bar.getByRole("button", { name: "Copy command" });
      const copyOutput = bar.getByRole("button", { name: "Copy output" });
      await copyCommand.click();
      await copyOutput.click();
      // Enter from the next control in the tab order. The shell itself handles Tab.
      const next = document.createElement("button");
      view.after(next);
      next.focus();
      await userEvent.keyboard("{Shift>}{Tab}{/Shift}");
      await expect.element(copyOutput).toHaveFocus();
      await userEvent.keyboard("{Shift>}{Tab}{/Shift}");
      await expect.element(copyCommand).toHaveFocus();
      await userEvent.keyboard("{Enter}");
      await userEvent.keyboard("{Tab}");
      await expect.element(copyOutput).toHaveFocus();
      await userEvent.keyboard("{Enter}");
      await vi.waitFor(() => expect(copied).toEqual([command, output, command, output]));
      expect(grid.getBoundingClientRect().toJSON()).toEqual(cells.toJSON());
    },
  );

  it.each([
    { command: "printf '%s' 'HELLO!'", output: "HELLO!" },
    { command: "printf '%20s' 'HELLO!'", output: "HELLO!".padStart(20) },
  ])(
    "keeps the copy target when '$command' shares a row with the next prompt (#899)",
    async ({ command, output }) => {
      const { screen, controller, show, copied } = await pane();
      const view = screen.getByTestId("terminal-host").element().parentElement!;
      const grid = view.querySelector(".xterm-screen")!;
      await document.fonts.ready;
      await vi.waitFor(() => {
        const cols = controller.terminal.cols;
        if (cols !== 26) {
          view.style.width = view.clientWidth + (26 - cols) * controller.cellSize().width + "px";
        }
        expect(cols).toBe(26);
      });
      await show(
        PROMPT +
          command +
          "\r\n\u001b]133;C\u0007" +
          output +
          "\u001b]133;D;0\u0007" +
          PROMPT +
          "pwd\r\n\u001b]133;C\u0007/srv/app\r\n\u001b]133;D;0\u0007" +
          PROMPT,
      );
      const cells = grid.getBoundingClientRect();
      const { height } = controller.cellSize();
      const pointAt = (row: number) => {
        grid.dispatchEvent(
          new PointerEvent("pointermove", {
            bubbles: true,
            clientX: cells.left + 5,
            clientY: cells.top + height * (row + 0.5),
          }),
        );
      };
      const bar = screen.getByRole("toolbar");
      const clickAfterHover = async (name: string) => {
        const button = bar.getByRole("button", { name });
        await userEvent.hover(button);
        await new Promise<void>((done) =>
          requestAnimationFrame(() => requestAnimationFrame(() => done())),
        );
        await button.click();
      };
      pointAt(0);
      await expect.element(bar).toBeVisible();
      const original = bar.element().getBoundingClientRect();
      await clickAfterHover("Copy command");
      await clickAfterHover("Copy output");
      await vi.waitFor(() => expect(copied).toEqual([command, output]));
      expect(original.bottom).toBeLessThanOrEqual(cells.top + height + 0.5);
      // Moving to the shared row itself should still choose the newer command.
      pointAt(1);
      await vi.waitFor(() =>
        expect(bar.element().getBoundingClientRect().top).toBeGreaterThanOrEqual(
          cells.top + height - 0.5,
        ),
      );
      await clickAfterHover("Copy command");
      await clickAfterHover("Copy output");
      await vi.waitFor(() => expect(copied).toEqual([command, output, "pwd", "/srv/app"]));
    },
  );

  it("keeps Open output clear beside both copy buttons when the full output was kept", async () => {
    const kept = { id: "a".repeat(32), bytes: 3, cut: false, kept: true };
    const opened: [string, string][] = [];
    const { screen, controller, show } = await pane(SSH, {
      beginRecord: () => (entry) => Promise.resolve(entry.mark ? kept : null),
      openOutput: (output, title) => opened.push([output.id, title]),
    });
    const view = screen.getByTestId("terminal-host").element().parentElement!;
    const grid = view.querySelector(".xterm-screen")!;
    await document.fonts.ready;
    // A narrow pane and a full output row leave three buttons little room.
    view.style.width = "240px";
    await vi.waitFor(() =>
      expect(Math.abs(240 - grid.getBoundingClientRect().width)).toBeLessThan(55),
    );
    const { terminal } = controller;
    await show(PROMPT);
    controller.type("make\r");
    await show(
      "make\r\n\u001b]133;C\u0007" +
        "x".repeat(terminal.cols - 1) +
        "\r\n\u001b]133;D;7\u0007" +
        PROMPT,
    );
    await vi.waitFor(() => expect(controller.copyTarget?.fullOutput).toEqual(kept));
    const cells = grid.getBoundingClientRect();
    const cell = controller.cellSize();
    grid.dispatchEvent(
      new PointerEvent("pointermove", {
        bubbles: true,
        clientX: cells.left + 5,
        clientY: cells.top + cell.height * 1.5,
      }),
    );
    const bar = screen.getByRole("toolbar", { name: /^Command/u });
    await expect.element(bar).toBeVisible();
    const bounds = bar.element().getBoundingClientRect();
    const edges = view.getBoundingClientRect();
    expect(bounds.left).toBeGreaterThanOrEqual(edges.left);
    expect(bounds.right).toBeLessThanOrEqual(edges.right);
    const buffer = terminal.buffer.active;
    for (const name of ["Copy command", "Copy output", "Open output"]) {
      const button = bar.getByRole("button", { name }).element();
      const box = button.getBoundingClientRect();
      expect(box.width).toBeGreaterThan(0);
      expect(box.height).toBeGreaterThan(0);
      expect(box.left).toBeGreaterThanOrEqual(bounds.left - 0.5);
      expect(box.right).toBeLessThanOrEqual(bounds.right + 0.5);
      expect(box.top).toBeGreaterThanOrEqual(bounds.top - 0.5);
      expect(box.bottom).toBeLessThanOrEqual(bounds.bottom + 0.5);
      expect(
        document
          .elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
          ?.closest("button"),
      ).toBe(button);
      // No button covers text, or the live cursor, on a row it crosses.
      for (let row = 0; row < terminal.rows; row++) {
        const y = cells.top + row * cell.height;
        if (box.bottom <= y + 0.5 || box.top >= y + cell.height - 0.5) continue;
        const line = buffer.getLine(buffer.viewportY + row)!;
        let end = 0;
        for (let col = 0; col < terminal.cols; col++) {
          const glyph = line.getCell(col)!;
          if (glyph.getChars()) end = col + glyph.getWidth();
        }
        if (buffer.viewportY + row === buffer.baseY + buffer.cursorY) {
          end = Math.max(end, Math.min(terminal.cols, buffer.cursorX + 1));
        }
        expect(box.left).toBeGreaterThanOrEqual(cells.left + end * cell.width - 0.5);
      }
    }
    const open = bar.getByRole("button", { name: "Open output" });
    await userEvent.hover(open);
    await new Promise<void>((done) =>
      requestAnimationFrame(() => requestAnimationFrame(() => done())),
    );
    await open.click();
    expect(opened).toEqual([[kept.id, "make"]]);
  });

  it("keeps both copy targets clear when the recording badge appears on the first row (#899)", async () => {
    const { screen, controller, show, copied } = await pane({ kind: "local", project: "home" });
    const view = screen.getByTestId("terminal-host").element().parentElement!;
    const grid = view.querySelector(".xterm-screen")!;
    const command = "echo report";
    const output = "report";
    await document.fonts.ready;
    view.style.width = "420px";
    await vi.waitFor(() =>
      expect(Math.abs(420 - grid.getBoundingClientRect().width)).toBeLessThan(55),
    );
    await show(
      PROMPT + command + "\r\n\u001b]133;C\u0007" + output + "\r\n\u001b]133;D;0\u0007" + PROMPT,
    );
    const cells = grid.getBoundingClientRect();
    grid.dispatchEvent(
      new PointerEvent("pointermove", {
        bubbles: true,
        clientX: cells.left + 5,
        clientY: cells.top + controller.cellSize().height / 2,
      }),
    );
    const bar = screen.getByRole("toolbar", { name: /^Command/u });
    await expect.element(bar).toBeVisible();
    const before = bar.element().getBoundingClientRect();
    const copyCommand = bar.getByRole("button", { name: "Copy command" });
    const copyOutput = bar.getByRole("button", { name: "Copy output" });
    // Change only the synthetic session's UI state while the pointer rests.
    controller.setRecording({
      id: "fixture",
      title: "Local shell",
      host: null,
      project: "home",
      session: null,
      startedMs: 0,
      durationMs: null,
      bytes: null,
      truncated: false,
      complete: false,
    });
    const badge = screen.getByTestId("recording-status");
    await expect.element(badge).toBeVisible();
    const rec = badge.element().getBoundingClientRect();
    expect(before.right).toBeGreaterThan(rec.left);
    expect(before.top).toBeLessThan(rec.bottom);
    await vi.waitFor(() =>
      expect(bar.element().getBoundingClientRect().right).toBeLessThanOrEqual(rec.left),
    );
    const click = async (button: Locator) => {
      await userEvent.hover(button);
      const box = button.element().getBoundingClientRect();
      expect(
        view.ownerDocument
          .elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
          ?.closest("button"),
      ).toBe(button.element());
      await button.click();
    };
    await click(copyCommand);
    await click(copyOutput);
    const next = document.createElement("button");
    view.after(next);
    next.focus();
    await userEvent.keyboard("{Shift>}{Tab}{/Shift}");
    await expect.element(copyOutput).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await userEvent.keyboard("{Shift>}{Tab}{/Shift}");
    await expect.element(copyCommand).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await vi.waitFor(() => expect(copied).toEqual([command, output, output, command]));
    expect(grid.getBoundingClientRect().toJSON()).toEqual(cells.toJSON());
    controller.setRecording(undefined);
    await vi.waitFor(() => expect(bar.element().getBoundingClientRect().right).toBe(before.right));
  });

  it("keeps both copy targets clickable when Find opens over the toolbar (#910)", async () => {
    const { screen, controller, show, copied } = await pane();
    await document.fonts.ready;
    await show(PROMPT + "echo item\r\n\u001b]133;C\u0007item\r\n\u001b]133;D;0\u0007" + PROMPT);
    controller.jumpToCommand(-1);
    const toolbar = screen.getByRole("toolbar", { name: /^Command/u });
    await expect.element(toolbar).toBeVisible();
    const initial = toolbar.element().getBoundingClientRect();
    controller.openFind();
    const find = screen.getByRole("search");
    await expect.element(find).toBeVisible();
    const box = find.element().getBoundingClientRect();
    expect(initial.right).toBeGreaterThan(box.left);
    expect(initial.top).toBeLessThan(box.bottom);
    await vi.waitFor(() => {
      const moved = toolbar.element().getBoundingClientRect();
      expect(moved.right <= box.left || moved.top >= box.bottom).toBe(true);
    });
    await toolbar.getByRole("button", { name: "Copy command" }).click();
    await toolbar.getByRole("button", { name: "Copy output" }).click();
    await vi.waitFor(() => expect(copied).toEqual(["echo item", "item"]));
    controller.closeFind();
    await expect.element(find).not.toBeInTheDocument();
    await vi.waitFor(() =>
      expect(toolbar.element().getBoundingClientRect().right).toBeGreaterThan(box.left),
    );
  });

  it("shows a dense block's exit code on hover and keyboard focus (#899)", async () => {
    const { screen, controller, show, copied } = await pane();
    await render(<TooltipLayer />);
    const view = screen.getByTestId("terminal-host").element().parentElement!;
    const grid = view.querySelector(".xterm-screen")!;
    view.style.width = "240px";
    await document.fonts.ready;
    await vi.waitFor(() => expect(grid.getBoundingClientRect().width).toBeLessThan(240));
    const marked = prompt(longFolder).replace("$ ", history.promptText);
    const text = "x".repeat(controller.terminal.cols - 1);
    await show(
      marked +
        history.command +
        "\r\n\u001b]133;C\u0007" +
        text +
        "\r\n\u001b]133;D;7\u0007" +
        marked,
    );
    expect(controller.jumpToCommand(-1)).toBe(true);
    const bar = screen.getByRole("toolbar", { name: /^Command/u });
    await expect.element(bar).toHaveAttribute("aria-orientation", "vertical");
    const command = bar.getByRole("button", { name: "Copy command" });
    const output = bar.getByRole("button", { name: "Copy output" });
    const tip = () => view.ownerDocument.querySelector('[role="tooltip"]');
    const expectTip = async (button: Locator) => {
      expect(button.element().hasAttribute("title")).toBe(false);
      const action = button.element().getAttribute("aria-label");
      await expect.poll(() => tip()?.textContent).toBe(action + ", exit 7");
      const tools = bar.element().getBoundingClientRect();
      const help = tip()!.getBoundingClientRect();
      expect(help.top >= tools.bottom || help.bottom <= tools.top).toBe(true);
    };
    const dismiss = async (button: Locator) => {
      await expectTip(button);
      await userEvent.keyboard("{Escape}");
      await expect.poll(tip).toBeNull();
    };
    await userEvent.hover(command);
    await expectTip(command);
    // Reading the command tooltip must not block a direct click on Copy output.
    const box = output.element().getBoundingClientRect();
    expect(
      document
        .elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
        ?.closest("button"),
    ).toBe(output.element());
    await output.click();
    await vi.waitFor(() => expect(copied).toEqual([text]));
    await userEvent.hover(command);
    await dismiss(command);
    await userEvent.hover(output);
    await dismiss(output);
    const next = document.createElement("button");
    view.after(next);
    next.focus();
    await userEvent.keyboard("{Shift>}{Tab}{/Shift}");
    await dismiss(output);
    await expect.element(output).toHaveFocus();
    await userEvent.keyboard("{Shift>}{Tab}{/Shift}");
    await dismiss(command);
    await expect.element(command).toHaveFocus();
  });

  it.each([20, 40])(
    "keeps a wrapped Git input and its cursor clear on a full %i-column screen (#899)",
    async (cols) => {
      const { controller, screen, show, copied } = await pane();
      const view = screen.getByTestId("terminal-host").element().parentElement!;
      const grid = view.querySelector(".xterm-screen")!;
      await document.fonts.ready;
      await vi.waitFor(() => {
        const current = controller.terminal.cols;
        if (current !== cols) {
          view.style.width =
            view.clientWidth + (cols - current) * controller.cellSize().width + "px";
        }
        expect(current).toBe(cols);
      });
      const promptText = "PS> ";
      const marked = prompt(longFolder).replace("$ ", promptText);
      const command = "echo " + "c".repeat(cols - promptText.length - 6);
      const git = "git commit -m ";
      const input = git + "x".repeat(3 * cols - promptText.length - git.length - 1);
      const activeRow = controller.terminal.rows - 3;
      const output = Array.from({ length: activeRow - 1 }, () => "o".repeat(cols - 1));
      await show(
        marked +
          command +
          "\r\n\u001b]133;C\u0007" +
          output.join("\r\n") +
          "\r\n\u001b]133;D;7\u0007" +
          marked +
          input,
      );
      const cells = grid.getBoundingClientRect();
      const cell = controller.cellSize();
      grid.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          clientX: cells.left + 4,
          clientY: cells.top + cell.height * 1.5,
        }),
      );
      const bar = screen.getByRole("toolbar", { name: /^Command/u });
      await expect.element(bar).toBeVisible();
      const bounds = bar.element().getBoundingClientRect();
      expect(bounds.top).toBeGreaterThanOrEqual(cells.top + 2 * cell.height - 0.5);
      expect(bounds.bottom).toBeLessThanOrEqual(cells.top + activeRow * cell.height + 0.5);
      expectClearActions(bar, controller, cells, bounds, longFolder);
      const buffer = controller.terminal.buffer.active;
      expect(buffer.cursorY).toBe(controller.terminal.rows - 1);
      await show("\u001b[2A");
      expect(buffer.cursorY).toBe(activeRow);
      await new Promise<void>((done) =>
        requestAnimationFrame(() => requestAnimationFrame(() => done())),
      );
      expectClearActions(bar, controller, cells, bar.element().getBoundingClientRect(), longFolder);
      await bar.getByRole("button", { name: "Copy command" }).click();
      await bar.getByRole("button", { name: "Copy output" }).click();
      await vi.waitFor(() => expect(copied).toEqual([command, output.join("\n")]));
      expect(buffer.getLine(buffer.viewportY + activeRow)?.translateToString(true)).toContain(git);
      expect(buffer.cursorY).toBe(activeRow);
    },
  );

  it.each([20, 40])(
    "keeps spaces in the header and copied block at %i columns (#885)",
    async (cols) => {
      const { controller, screen, show, copied } = await pane();
      const view = screen.getByTestId("terminal-host").element().parentElement!;
      await document.fonts.ready;
      await vi.waitFor(() => {
        const current = controller.terminal.cols;
        if (current !== cols) {
          view.style.width = `${view.clientWidth + (cols - current) * controller.cellSize().width}px`;
        }
        expect(current).toBe(cols);
      });

      const command = "echo abcdefghijkl two";
      // At 20 columns the first output line fills its last cell with a space.
      // The second leaves that cell unused because the wide glyph needs two.
      const output = [
        "1234567890123456789 two",
        "1234567890123456789界",
        "",
        ...Array.from({ length: controller.terminal.rows }, (_, i) => `line ${i}`),
      ];
      await show(
        `${PROMPT}${command}\r\n\u001b]133;C\u0007${output.join("\r\n")}\u001b]133;D;0\u0007${PROMPT}`,
      );

      const header = screen.getByRole("button", { name: /^Scroll to /u });
      await expect.element(header).toBeVisible();
      const shown = header.element().textContent;
      await header.click();
      const actions = screen.getByRole("toolbar", { name: /^Command/u });
      await actions.getByRole("button", { name: "Copy command" }).click();
      await actions.getByRole("button", { name: "Copy output" }).click();
      expect({ shown, copied }).toEqual({ shown: command, copied: [command, output.join("\n")] });
    },
  );

  it("shows its folder and time on hover, and copies its command and output", async () => {
    const { show, controller, screen, copied } = await pane();
    await show(`${PROMPT}printf 'a\\nb\\n'\r\n\u001b]133;C\u0007a\r\nb\r\n\u001b]133;D;0\u0007`);
    await show(PROMPT);
    const rows = screen.container.querySelector<HTMLElement>(".xterm-screen")!;
    const cell = controller.cellSize();
    const rect = rows.getBoundingClientRect();
    rows.dispatchEvent(
      new PointerEvent("pointermove", {
        bubbles: true,
        clientX: rect.left + 10,
        clientY: rect.top + cell.height * 1.5,
      }),
    );
    const bar = await vi.waitFor(() => {
      const found = screen.container.querySelector<HTMLElement>(".tm-block-bar");
      expect(found).not.toBeNull();
      return found!;
    });
    expect(bar.getAttribute("aria-label")).toMatch(/^Command in \/srv\/app, ran in \d/u);
    bar.querySelector<HTMLButtonElement>('[aria-label="Copy command"]')!.click();
    bar.querySelector<HTMLButtonElement>('[aria-label="Copy output"]')!.click();
    await vi.waitFor(() => expect(copied).toEqual(["printf 'a\\nb\\n'", "a\nb"]));
    // Below the last block, on the waiting prompt, there is none.
    rows.dispatchEvent(
      new PointerEvent("pointermove", {
        bubbles: true,
        clientX: rect.left + 10,
        clientY: rect.top + cell.height * 3.5,
      }),
    );
    await vi.waitFor(() => expect(screen.container.querySelector(".tm-block-bar")).toBeNull());
  });

  it("reads a command typed in the terminal from the screen", async () => {
    const { show, controller } = await pane();
    await show(`${PROMPT}uname\r\n\u001b]133;C\u0007Linux\r\n\u001b]133;D;0\u0007${PROMPT}`);
    const rect = controller.terminal
      .element!.querySelector(".xterm-screen")!
      .getBoundingClientRect();
    const block = controller.blockAtPoint(
      rect.left + 5,
      rect.top + controller.cellSize().height / 2,
    );
    expect(block).toMatchObject({ rows: 2, hasOutput: true, exit: 0 });
  });

  it("forgets the blocks a cleared screen erased, but not for a full-screen program's screen", async () => {
    const { show, controller } = await pane();
    await show(`${PROMPT}uname\r\n\u001b]133;C\u0007Linux\r\n\u001b]133;D;0\u0007${PROMPT}`);
    const rect = controller.terminal
      .element!.querySelector(".xterm-screen")!
      .getBoundingClientRect();
    const first = () =>
      controller.blockAtPoint(rect.left + 5, rect.top + controller.cellSize().height / 2);
    const before = first()?.id;
    expect(before).toBeDefined();
    // A full-screen program clears its own screen.
    await show("\u001b[?1049h\u001b[2J\u001b[?1049l");
    expect(first()?.id).toBe(before);
    // ConPTY's `cls`: each line blanked, then the history cleared.
    const blank = "\u001b[K\r\n".repeat(controller.terminal.rows - 1);
    const cls = `\u001b[H${blank}\u001b[K\u001b[H\u001b[3J`;
    await show(`cls\r\n\u001b]133;C\u0007${cls}\u001b]133;D;0\u0007${PROMPT}`);
    expect(first()).toBeUndefined();
    // The next command's block is the only one on those lines.
    await show(`pwd\r\n\u001b]133;C\u0007/srv/app\r\n\u001b]133;D;0\u0007${PROMPT}`);
    expect(first()).toMatchObject({ rows: 2, hasOutput: true, exit: 0 });
    expect(first()?.id).not.toBe(before);
    // Clearing only the scrollback leaves the shown blocks.
    const kept = first()?.id;
    await show("\u001b[3J");
    expect(first()?.id).toBe(kept);
  });

  it("takes the folder a prompt reports after a line that ran nothing, and without command marks", async () => {
    const { show, controller } = await pane();
    await show(prompt("/srv/app"));
    expect(controller.folder).toBe("/srv/app");
    // A line that ran nothing ends no command.
    await show(`\r\n${prompt("/srv/app")}`);
    expect(controller.folder).toBe("/srv/app");
    // A shell that marks only its prompts (bash 3.2) changes folder.
    await show(`cd /tmp\r\n${prompt("/tmp")}`);
    expect(controller.folder).toBe("/tmp");
    expect(controller.trustedFolder).toBe("/tmp");
    // A running command keeps the followed folder until the next prompt reports one.
    await show("sleep 5\r\n\u001b]133;C\u0007");
    expect(controller.trustedFolder).toBe("/tmp");
    await show(`\u001b]133;D;0\u0007${prompt("/srv")}`);
    expect(controller.trustedFolder).toBe("/srv");
  });

  it("follows no folder from another machine or one that could name a network share", async () => {
    const { show, controller } = await pane();
    await show(prompt("/srv/app"));
    expect(controller.trustedFolder).toBe("/srv/app");
    // A nested SSH session reports its own machine: not this shell's folder.
    await show(
      `ssh other\r\n\u001b]133;A\u0007\u001b]7;file://other.example/home/me\u0007$ \u001b]133;B\u0007`,
    );
    expect(controller.trustedFolder).toBeUndefined();
    // A forged report of a share, `/\\attacker\\share`, is never followed.
    await show(`\r\n${prompt("/%5Cattacker.example%5Cshare")}`);
    expect(controller.trustedFolder).toBeUndefined();
    await show(`\r\n${prompt("/tmp")}`);
    expect(controller.trustedFolder).toBe("/tmp");
  });

  it("keeps the folder the prompt reported for Copy working directory after early typing", async () => {
    const { show, controller } = await pane();
    // Keys typed before the first prompt: the shell's machine name is never learned.
    controller.type("ls");
    await show(prompt("/srv/app"));
    await show(`cd /tmp\r\n${prompt("/tmp")}`);
    expect(controller.folder).toBe("/tmp");
    // The tree, which opens folders without a click, does not follow it.
    expect(controller.trustedFolder).toBeUndefined();
  });

  it("forgets a block that began in the scrollback when the screen is erased", async () => {
    const { show, controller } = await pane();
    const lines = Array.from({ length: controller.terminal.rows + 5 }, (_, i) => `line ${i}`);
    await show(
      `${PROMPT}seq\r\n\u001b]133;C\u0007${lines.join("\r\n")}\r\n\u001b]133;D;0\u0007${PROMPT}`,
    );
    const rect = controller.terminal
      .element!.querySelector(".xterm-screen")!
      .getBoundingClientRect();
    // The block's command line, at the top of the history.
    const atTop = () => {
      controller.terminal.scrollToTop();
      return controller.blockAtPoint(rect.left + 5, rect.top + controller.cellSize().height / 2);
    };
    expect(atTop()).toMatchObject({ rows: lines.length + 1, hasOutput: true });
    // `clear` where the terminal description has no E3: the history stays.
    await show(`clear\r\n\u001b]133;C\u0007\u001b[H\u001b[2J`);
    expect(atTop()).toBeUndefined();
    // A long command that clears the screen before it ends: no block spans the clear.
    await show(
      `${PROMPT}watch\r\n\u001b]133;C\u0007${lines.join("\r\n")}\u001b[H\u001b[2Jafter\r\n\u001b]133;D;0\u0007${PROMPT}`,
    );
    const buffer = controller.terminal.buffer.active;
    const row = Array.from({ length: buffer.length }, (_, y) => y).findLast((y) =>
      buffer.getLine(y)?.translateToString(true).endsWith("$ watch"),
    );
    expect(row).toBeDefined();
    controller.terminal.scrollToLine(row!);
    expect(
      controller.blockAtPoint(rect.left + 5, rect.top + controller.cellSize().height / 2),
    ).toBeUndefined();
  });

  it("takes an erase from the top-left corner for a clear, and keeps a command that redraws below it", async () => {
    const { show, controller } = await pane();
    const rect = controller.terminal
      .element!.querySelector(".xterm-screen")!
      .getBoundingClientRect();
    const buffer = controller.terminal.buffer.active;
    const blockOf = (command: string) => {
      const row = Array.from({ length: buffer.length }, (_, y) => y).findLast((y) =>
        buffer.getLine(y)?.translateToString(true).endsWith(`$ ${command}`),
      );
      expect(row).toBeDefined();
      controller.terminal.scrollToLine(row!);
      const { height } = controller.cellSize();
      return controller.blockAtPoint(
        rect.left + 5,
        rect.top + (row! - buffer.viewportY + 0.5) * height,
      );
    };
    // Node's console.clear(), the cursor home then ED 0, once the command
    // line is in the history.
    const lines = Array.from({ length: controller.terminal.rows + 2 }, (_, i) => `line ${i}`);
    await show(
      `${PROMPT}node\r\n\u001b]133;C\u0007${lines.join("\r\n")}\u001b[1;1H\u001b[Jafter\r\n\u001b]133;D;0\u0007${PROMPT}`,
    );
    expect(blockOf("node")).toBeUndefined();
    // A progress display that goes back up over its own lines and erases from there.
    await show(
      `pull\r\n\u001b]133;C\u0007a 10%\r\nb 10%\r\n\u001b[2A\r\u001b[Ja done\r\nb done\r\n\u001b]133;D;0\u0007${PROMPT}`,
    );
    expect(blockOf("pull")).toMatchObject({ rows: 3, hasOutput: true });
  });
});

/** Three finished commands, the last with more output than the screen shows. */
async function three() {
  const opened = await pane();
  const long = Array.from({ length: opened.controller.terminal.rows + 5 }, (_, i) => `row ${i}`);
  const run = (command: string, output: string) =>
    `${PROMPT}${command}\r\n\u001b]133;C\u0007${output}\r\n\u001b]133;D;0\u0007`;
  await opened.show(run("one", "1") + run("two", "2") + run("seq", long.join("\r\n")) + PROMPT);
  return opened;
}

/** The text of the view's top row. */
function top(controller: TerminalController): string | undefined {
  const buffer = controller.terminal.buffer.active;
  return buffer.getLine(buffer.viewportY)?.translateToString(true);
}

describe("moving between commands", () => {
  it("scrolls each command to the top, shows its block, and goes back to the end", async () => {
    const { controller, screen } = await three();
    expect(controller.canJump).toBe(true);
    expect(controller.jumpToCommand(-1)).toBe(true);
    expect(top(controller)).toBe("$ seq");
    const bar = () => screen.container.querySelector(".tm-block-bar");
    await vi.waitFor(() => expect(bar()).not.toBeNull());
    controller.jumpToCommand(-1);
    expect(top(controller)).toBe("$ two");
    controller.jumpToCommand(-1);
    expect(top(controller)).toBe("$ one");
    // The first command is as far as it goes.
    controller.jumpToCommand(-1);
    expect(top(controller)).toBe("$ one");
    controller.jumpToCommand(1);
    expect(top(controller)).toBe("$ two");
    controller.jumpToCommand(1);
    controller.jumpToCommand(1);
    const buffer = controller.terminal.buffer.active;
    expect(buffer.viewportY).toBe(buffer.baseY);
    expect(controller.chosenBlock).toBeUndefined();
    await vi.waitFor(() => expect(bar()).toBeNull());
  });

  it("keeps a command whose output fills the view in a header that scrolls back to it", async () => {
    const { controller, screen } = await three();
    const header = () =>
      screen.container.querySelector<HTMLButtonElement>(".tm-block-sticky-command");
    // At the end the command line of the long output is above the view.
    await vi.waitFor(() => expect(header()?.textContent).toContain("seq"));
    header()!.click();
    expect(top(controller)).toBe("$ seq");
    await vi.waitFor(() => expect(header()).toBeNull());
    expect(controller.chosenBlock).toMatchObject({ firstRow: 0, hasOutput: true });
  });

  it("copies the chosen command's output from the keyboard, else the last one's, and says so", async () => {
    const { controller, screen, copied } = await three();
    expect(await controller.copyBlock(controller.copyTarget!.id, "output")).toBe("copied");
    expect(copied.at(-1)).toMatch(/^row 0\nrow 1\n/u);
    controller.jumpToCommand(-1);
    controller.jumpToCommand(-1);
    expect(controller.copyTarget?.id).toBe(controller.chosenBlock?.id);
    await controller.copyBlock(controller.copyTarget!.id, "output");
    expect(copied.at(-1)).toBe("2");
    // A click on the bar's button says it copied, and its tick goes back.
    await vi.waitFor(() => expect(screen.container.querySelector(".tm-block-bar")).not.toBeNull());
    const button = () =>
      screen.container.querySelector<HTMLButtonElement>('[aria-label="Copy output"]')!;
    const said = () => screen.container.querySelector('[aria-live="polite"]')?.textContent;
    // The keyboard copy above shows the same feedback as a toolbar click.
    await vi.waitFor(() => expect(said()).toBe("Copied output"));
    await vi.waitFor(() => expect(said()).toBe(""), { timeout: 3000 });
    const icon = button().innerHTML;
    button().click();
    await vi.waitFor(() => expect(said()).toBe("Copied output"));
    expect(button().innerHTML).not.toBe(icon);
    // The same copy again is a new message, so it is said again.
    const message = screen.container.querySelector('[aria-live="polite"] > span');
    button().click();
    await vi.waitFor(() =>
      expect(screen.container.querySelector('[aria-live="polite"] > span')).not.toBe(message),
    );
    expect(said()).toBe("Copied output");
    await vi.waitFor(() => expect(button().innerHTML).toBe(icon), { timeout: 3000 });
    expect(said()).toBe("");
  });

  it("chooses the last command first, even when every command is on screen", async () => {
    const { controller, show } = await pane();
    await show(`${PROMPT}one\r\n\u001b]133;C\u00071\r\n\u001b]133;D;0\u0007`);
    await show(`${PROMPT}two\r\n\u001b]133;C\u00072\r\n\u001b]133;D;0\u0007${PROMPT}`);
    controller.jumpToCommand(-1);
    expect(controller.chosenBlock).toMatchObject({ firstRow: 2 });
    controller.jumpToCommand(-1);
    expect(controller.chosenBlock).toMatchObject({ firstRow: 0 });
  });

  it("leaves a blank output uncopied, and says why", async () => {
    const { controller, show, copied } = await pane();
    await show(`${PROMPT}echo\r\n\u001b]133;C\u0007\r\n\u001b]133;D;0\u0007${PROMPT}`);
    expect(await controller.copyBlock(controller.copyTarget!.id, "output")).toBe("blank");
    expect(copied).toEqual([]);
  });

  it("offers no block to copy or choose while a full-screen program has the screen", async () => {
    const { controller, show } = await three();
    controller.jumpToCommand(-1);
    expect(controller.chosenBlock).toBeDefined();
    await show("\u001b[?1049hFILE CONTENT");
    expect(controller.chosenBlock).toBeUndefined();
    expect(controller.copyTarget).toBeUndefined();
    await show("\u001b[?1049l");
    expect(controller.copyTarget).toBeDefined();
  });

  it("forgets its blocks on a reset, whose lines the next output takes", async () => {
    const { controller, show } = await three();
    await show("\u001bc");
    expect(controller.canJump).toBe(false);
    expect(controller.copyTarget).toBeUndefined();
    expect(controller.stickyBlock()).toBeUndefined();
  });

  it("counts from the view once a scroll takes the chosen block away, and stays at the end going on", async () => {
    const { controller } = await three();
    // Following the output, there is no next command.
    controller.jumpToCommand(1);
    expect(controller.chosenBlock).toBeUndefined();
    controller.jumpToCommand(-1);
    controller.jumpToCommand(-1);
    controller.jumpToCommand(-1);
    expect(top(controller)).toBe("$ one");
    // The wheel takes the view to the end: the choice ends with it.
    controller.terminal.scrollToBottom();
    expect(controller.chosenBlock).toBeUndefined();
    controller.jumpToCommand(-1);
    expect(top(controller)).toBe("$ seq");
  });

  it("does not move on a full-screen program's screen or without commands", async () => {
    const empty = await pane();
    await empty.show(PROMPT);
    expect(empty.controller.canJump).toBe(false);
    expect(empty.controller.jumpToCommand(-1)).toBe(false);
    const { controller, show } = await three();
    await show("\u001b[?1049h");
    expect(controller.canJump).toBe(false);
    await show("\u001b[?1049l");
    expect(controller.canJump).toBe(true);
  });
});

/** A prompt as the scripts mark it, its folder reported between its start and its input's. */
function prompt(dir: string): string {
  return `\u001b]133;A\u0007\u001b]7;file://db.example${dir}\u0007$ \u001b]133;B\u0007`;
}
