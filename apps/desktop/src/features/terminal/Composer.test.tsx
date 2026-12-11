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
    <TerminalView controller={controller} branch="main" className="h-[400px] w-[700px]" />,
  );
  await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
  const show = async (text: string) => {
    sessions.events?.onOutput(new TextEncoder().encode(text));
    await new Promise<void>((done) => controller.terminal.write("", done));
  };
  const written = () => sessions.session.write.mock.calls.map(([data]) => data).join("");
  const field = () => screen.container.querySelector<HTMLTextAreaElement>(".tm-composer textarea");
  const composer = () => screen.container.querySelector<HTMLElement>('[data-testid="composer"]');
  return { controller, screen, show, written, field, composer, copied, sessions };
}

/** A pane whose shell marked its prompt, with the input focused. */
async function atPrompt() {
  const p = await pane();
  await p.show(PROMPT);
  await vi.waitFor(() => expect(p.composer()?.dataset["active"]).toBe("true"));
  p.controller.focus();
  expect(document.activeElement).toBe(p.field());
  return p;
}

describe("the command input under a shell pane", () => {
  it("is not there for a shell that marks no prompts, and the terminal keeps its keys", async () => {
    const { controller, composer, show, written } = await pane();
    await show("$ ");
    controller.focus();
    expect(composer()).toBeNull();
    expect(document.activeElement?.closest(".xterm")).not.toBeNull();
    await userEvent.keyboard("ls");
    await vi.waitFor(() => expect(written()).toBe("ls"));
  });

  it("shows chips for the shell, the folder and the branch", async () => {
    const { composer } = await atPrompt();
    const chips = [...composer()!.querySelectorAll(".tm-composer-chip")].map((c) => c.textContent);
    expect(chips).toEqual(["/srv/app", "main"]);
  });

  it("runs on Enter, steps aside while the command runs, and comes back at the next prompt", async () => {
    const { show, written, field, composer, controller } = await atPrompt();
    await userEvent.keyboard("ls -la");
    expect(field()!.value).toBe("ls -la");
    expect(composer()!.querySelector(".sh-cmd")?.textContent).toBe("ls");
    expect(composer()!.querySelector(".sh-flag")?.textContent).toBe("-la");
    await userEvent.keyboard("{Enter}");
    await vi.waitFor(() => expect(written()).toBe("ls -la\r"));
    expect(field()!.value).toBe("");
    // The shell echoes the line and runs it: keys go to the terminal.
    await show("ls -la\r\n\u001b]133;C\u0007");
    await vi.waitFor(() => expect(composer()!.dataset["active"]).toBe("false"));
    expect(document.activeElement?.closest(".xterm")).not.toBeNull();
    await userEvent.keyboard("q");
    await vi.waitFor(() => expect(written()).toBe("ls -la\rq"));
    await show(`total 0\r\n\u001b]133;D;0\u0007${PROMPT}`);
    await vi.waitFor(() => expect(document.activeElement).toBe(field()));
    expect(controller.composerHistory).toEqual(["ls -la"]);
  });

  it("adds lines with Shift+Enter or a trailing backslash, and runs them all as one paste", async () => {
    const { show, written, field, composer } = await atPrompt();
    await show("\u001b[?2004h");
    await userEvent.keyboard("make \\{Enter}all{Shift>}{Enter}{/Shift}echo done");
    expect(field()!.value).toBe("make \\\nall\necho done");
    expect(composer()!.textContent).toContain("Enter runs all 3 lines.");
    expect(written()).toBe("");
    await userEvent.keyboard("{Enter}");
    await vi.waitFor(() =>
      expect(written()).toBe("\u001b[200~make \\\nall\necho done\u001b[201~\r"),
    );
  });

  it("sends lines one by one to a shell without bracketed paste", async () => {
    const { written, show, controller, copied } = await atPrompt();
    await userEvent.keyboard("cd /tmp{Shift>}{Enter}{/Shift}ls{Enter}");
    await vi.waitFor(() => expect(written()).toBe("cd /tmp\rls\r"));
    // Two commands ran; the history keeps the one the user sent.
    await show(`cd /tmp\r\n\u001b]133;C\u0007\u001b]133;D;0\u0007${PROMPT}`);
    await show(`ls\r\n\u001b]133;C\u0007a.txt\r\n\u001b]133;D;0\u0007${PROMPT}`);
    expect(controller.composerHistory).toEqual(["cd /tmp\nls"]);
    const rect = controller.terminal
      .element!.querySelector(".xterm-screen")!
      .getBoundingClientRect();
    const first = controller.blockAtPoint(
      rect.left + 5,
      rect.top + controller.cellSize().height / 2,
    );
    expect(first).toMatchObject({ rows: 1, hasOutput: false });
    await controller.copyBlock(first!.id, "command");
    expect(copied).toEqual(["cd /tmp"]);
  });

  it("keeps a pasted command's lines and never runs it", async () => {
    const { written, field } = await atPrompt();
    const data = new DataTransfer();
    data.setData("text/plain", "git add .\r\ngit commit\r\n");
    field()!.dispatchEvent(
      new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }),
    );
    await vi.waitFor(() => expect(field()!.value).toBe("git add .\ngit commit\n"));
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(written()).toBe("");
  });

  it("browses history from the first line, and Escape brings back the draft", async () => {
    const { show, field, controller } = await atPrompt();
    const run = async (command: string) => {
      await userEvent.keyboard(`${command}{Enter}`);
      await show(`${command}\r\n\u001b]133;C\u0007\u001b]133;D;0\u0007${PROMPT}`);
      await vi.waitFor(() => expect(document.activeElement).toBe(field()));
    };
    await run("git status");
    await run("ls");
    expect(controller.composerHistory).toEqual(["git status", "ls"]);
    await userEvent.keyboard("g{ArrowUp}");
    expect(field()!.value).toBe("git status");
    await userEvent.keyboard("{Escape}");
    expect(field()!.value).toBe("g");
    await userEvent.keyboard("{Backspace}{ArrowUp}{ArrowUp}");
    expect(field()!.value).toBe("git status");
    await userEvent.keyboard("{ArrowDown}");
    expect(field()!.value).toBe("ls");
  });

  it("clears its text on Ctrl+C, and interrupts the shell when empty", async () => {
    const { written, field } = await atPrompt();
    await userEvent.keyboard("sleep 9{Control>}c{/Control}");
    expect(field()!.value).toBe("");
    expect(written()).toBe("");
    await userEvent.keyboard("{Control>}c{/Control}");
    await vi.waitFor(() => expect(written()).toBe("\u0003"));
  });

  it("gives the terminal its keys for text on the shell's own line, a full-screen program or a password", async () => {
    const { show, composer, controller } = await atPrompt();
    await show("git sta");
    await vi.waitFor(() => expect(composer()!.dataset["active"]).toBe("false"));
    expect(document.activeElement?.closest(".xterm")).not.toBeNull();
    await show(`\r\n${PROMPT}`);
    await vi.waitFor(() => expect(composer()!.dataset["active"]).toBe("true"));
    await show("\u001b[?1049h");
    await vi.waitFor(() => expect(composer()!.dataset["active"]).toBe("false"));
    await show(`\u001b[?1049l\r\n${PROMPT}`);
    await vi.waitFor(() => expect(composer()!.dataset["active"]).toBe("true"));
    await show("\r\n\u001b]133;A\u0007Password: \u001b]133;B\u0007");
    await vi.waitFor(() => expect(composer()!.dataset["active"]).toBe("false"));
    expect(controller.submitComposer("hunter2")).toBe(false);
  });

  it("leaves focus in the terminal once the user types there, until they use the input again", async () => {
    const { controller, field, show, written } = await atPrompt();
    await userEvent.keyboard("{Escape}");
    expect(document.activeElement?.closest(".xterm")).not.toBeNull();
    controller.focus();
    expect(document.activeElement?.closest(".xterm")).not.toBeNull();
    await userEvent.keyboard("x");
    await vi.waitFor(() => expect(written()).toBe("x"));
    await show(`x\r\n\u001b]133;C\u0007\u001b]133;D;0\u0007${PROMPT}`);
    controller.focus();
    expect(document.activeElement?.closest(".xterm")).not.toBeNull();
    await userEvent.click(field()!);
    expect(document.activeElement).toBe(field());
    controller.terminal.focus();
    controller.focus();
    expect(document.activeElement).toBe(field());
  });

  it("takes focus from its own terminal at a fresh shell's first prompt", async () => {
    const { controller, show, field } = await pane();
    controller.focus();
    expect(document.activeElement?.closest(".xterm")).not.toBeNull();
    await show(PROMPT);
    await vi.waitFor(() => expect(document.activeElement).toBe(field()));
  });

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

  it("is not there in a serial pane", async () => {
    const { composer, show } = await pane({
      kind: "serial",
      port: { path: "COM3", baud: 9600, dataBits: 8, parity: "none", stopBits: 1, flow: "none" },
    });
    await show(PROMPT);
    expect(composer()).toBeNull();
  });
});

describe("a command's block", () => {
  it("shows its folder and time on hover, and copies its command and output", async () => {
    const { show, controller, screen, copied } = await atPrompt();
    await userEvent.keyboard("printf 'a\\nb\\n'{Enter}");
    await show("printf 'a\\nb\\n'\r\n\u001b]133;C\u0007a\r\nb\r\n\u001b]133;D;0\u0007");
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
    expect(controller.composerHistory).toEqual(["uname"]);
    const rect = controller.terminal
      .element!.querySelector(".xterm-screen")!
      .getBoundingClientRect();
    const block = controller.blockAtPoint(
      rect.left + 5,
      rect.top + controller.cellSize().height / 2,
    );
    expect(block).toMatchObject({ rows: 2, hasOutput: true, exit: 0 });
  });
});
