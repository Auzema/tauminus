// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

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
// The app's styles, so the pane has the size it has in the app.
import "@/app/styles.css";

import { TerminalController } from "./controller.ts";
import { TerminalView } from "./TerminalView.tsx";

/** One session the test answers for the shell. */
class FakeSessions implements SessionClient {
  events: SessionEvents | undefined;
  session = {
    id: 1,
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

async function pane(spec: SessionSpec = SSH) {
  const sessions = new FakeSessions();
  const copied: string[] = [];
  const controller = new TerminalController(sessions, {
    spec,
    copy: (text) => copied.push(text),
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
  it.each([
    { width: 240, length: "long" },
    { width: 320, length: "long" },
    { width: 320, length: "long", promptText: "QA_PS_PROFILE> " },
    { width: 704, length: "long", promptText: "QA_PS_PROFILE> " },
    { width: 960, length: "long" },
    { width: 320, length: "short" },
    { width: 960, length: "short" },
  ])(
    "keeps a hovered command readable at $width px with a $length folder (#899, case $i)",
    async ({ width, length, promptText = "$ " }) => {
      const folder = length === "long" ? longFolder : "/srv";
      const { screen, controller, show, copied } = await pane();
      const view = screen.getByTestId("terminal-host").element().parentElement!;
      const grid = view.querySelector(".xterm-screen")!;
      view.style.width = width + "px";
      await document.fonts.ready;
      await vi.waitFor(() =>
        expect(Math.abs(width - grid.getBoundingClientRect().width)).toBeLessThan(40),
      );

      const markedPrompt = prompt(folder).replace("$ ", promptText);
      const command = width === 704 ? "Write-Output OUT_2989bf_powershell" : "echo report";
      await show(
        markedPrompt +
          command +
          "\r\n\u001b]133;C\u0007report\r\n\u001b]133;D;7\u0007" +
          markedPrompt,
      );
      const cells = grid.getBoundingClientRect();
      const cell = controller.cellSize();
      grid.dispatchEvent(
        new PointerEvent("pointermove", {
          bubbles: true,
          clientX: cells.left + 5,
          clientY: cells.top + cell.height * 1.5,
        }),
      );
      const bar = screen.getByRole("toolbar", {
        name: "Command in " + folder + ", ran in",
        exact: false,
      });
      await expect.element(bar).toBeVisible();
      const bounds = bar.element().getBoundingClientRect();
      expect(bounds.left).toBeGreaterThanOrEqual(
        cells.left + (promptText + command).length * cell.width,
      );
      expect(bounds.right).toBeLessThanOrEqual(view.getBoundingClientRect().right);
      expect(bounds.bottom).toBeLessThanOrEqual(cells.top + cell.height + 0.5);
      for (const name of ["Copy command", "Copy output"]) {
        const button = bar.getByRole("button", { name }).element();
        const box = button.getBoundingClientRect();
        expect(box.left).toBeGreaterThanOrEqual(bounds.left);
        expect(box.right).toBeLessThanOrEqual(bounds.right);
        expect(box.bottom).toBeLessThanOrEqual(bounds.bottom);
        expect(
          document
            .elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
            ?.closest("button"),
        ).toBe(button);
      }
      const path = bar.getByText(folder, { exact: true }).element();
      expect(path.scrollWidth > path.clientWidth).toBe(folder === longFolder);
      const exit = bar.getByText("exit 7").element();
      const status = exit.getBoundingClientRect();
      const head = exit.parentElement!.getBoundingClientRect();
      expect(status.left).toBeGreaterThanOrEqual(head.left);
      expect(status.right).toBeLessThanOrEqual(head.right + 0.5);

      const copyCommand = bar.getByRole("button", { name: "Copy command" });
      await copyCommand.click();
      copyCommand.element().focus();
      await userEvent.keyboard("{Tab}");
      await expect.element(bar.getByRole("button", { name: "Copy output" })).toHaveFocus();
      await userEvent.keyboard("{Enter}");
      await vi.waitFor(() => expect(copied).toEqual([command, "report"]));
      expect(grid.getBoundingClientRect().toJSON()).toEqual(cells.toJSON());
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
    const icon = button().innerHTML;
    button().click();
    const said = () => screen.container.querySelector('[aria-live="polite"]')?.textContent;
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
