// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";

import type { Marker, Screen, ScreenLine } from "./screen-line.ts";
import { CommandRecorder, type RecordedCommand } from "./recorder.ts";
import { MarkCounter } from "./shell-marks.ts";

const PROMPT = "user@box:~$ ";

/** A normal-buffer screen the test writes, with markers that follow rows. */
class FakeScreen {
  rows: { text: string; wrapped: boolean }[] = [{ text: "", wrapped: false }];
  cursorX = 0;
  /** The cursor's row, when not the last (moved back with Left or Home). */
  cursorRow: number | undefined;
  type: "normal" | "alternate" = "normal";
  readonly markers: { line: number; dispose(): void }[] = [];

  /** Prints text at the cursor, as the shell's echo or output would. */
  print(text: string): void {
    for (const char of text) {
      if (char === "\n") {
        this.rows.push({ text: "", wrapped: false });
        this.cursorX = 0;
        continue;
      }
      const row = this.rows[this.rows.length - 1]!;
      row.text = row.text.slice(0, this.cursorX) + char + row.text.slice(this.cursorX + 1);
      this.cursorX += 1;
    }
  }

  /** Redraws the cursor's row, as a line editor does on recall or search. */
  redraw(text: string): void {
    const row = this.rows[this.rows.length - 1]!;
    row.text = text;
    this.cursorX = text.length;
  }

  /**
   * Ctrl+L, as xterm.js does it: the rows scroll up out of view and the
   * cursor starts a fresh row; markers keep the rows they were on.
   */
  clear(): void {
    this.rows.push({ text: "", wrapped: false });
    this.cursorX = 0;
  }

  /** Wraps the cursor's row at `width`, as a narrow terminal would. */
  wrap(width: number): void {
    const last = this.rows.pop()!;
    for (let at = 0; at < last.text.length || at === 0; at += width) {
      this.rows.push({ text: last.text.slice(at, at + width), wrapped: at > 0 });
    }
    this.cursorX = this.rows[this.rows.length - 1]!.text.length;
  }

  /**
   * Narrows the terminal, as xterm.js reflows: row `y` splits at `width`,
   * the new rows go after it, and markers below move down with their rows.
   */
  reflow(y: number, width: number): void {
    const row = this.rows[y]!;
    const parts: { text: string; wrapped: boolean }[] = [];
    for (let at = width; at < row.text.length; at += width) {
      parts.push({ text: row.text.slice(at, at + width), wrapped: true });
    }
    row.text = row.text.slice(0, width);
    this.rows.splice(y + 1, 0, ...parts);
    for (const marker of this.markers) if (marker.line > y) marker.line += parts.length;
  }

  /** Drops the oldest `n` rows, as a full scrollback does; their markers go. */
  trim(n: number): void {
    this.rows.splice(0, n);
    for (const marker of this.markers) marker.line = marker.line - n < 0 ? -1 : marker.line - n;
  }

  screen(): Screen {
    const rows = this.rows;
    return {
      type: this.type,
      cursorX: this.cursorX,
      cursorY: this.cursorRow ?? rows.length - 1,
      baseY: 0,
      length: rows.length,
      getLine: (y): ScreenLine | undefined => {
        const row = rows[y];
        if (!row) return undefined;
        return {
          isWrapped: row.wrapped,
          translateToString: (trimRight, start = 0, end = row.text.length) => {
            const text = row.text.slice(start, end);
            return trimRight ? text.trimEnd() : text;
          },
        };
      },
    };
  }

  mark(): Marker {
    const marker = {
      line: this.cursorRow ?? this.rows.length - 1,
      dispose() {
        this.line = -1;
      },
    };
    this.markers.push(marker);
    return marker;
  }
}

function setup(prompt = PROMPT) {
  const screen = new FakeScreen();
  const recorded: RecordedCommand[] = [];
  let now = 1_000;
  const recorder = new CommandRecorder({
    screen: () => screen.screen(),
    mark: () => screen.mark(),
    beginRecord: () => (entry) => {
      recorded.push(entry);
    },
    now: () => now,
  });
  /** The user types `keys` and the shell echoes them. */
  const type = (keys: string) => {
    for (const key of keys) {
      recorder.input(key);
      screen.print(key);
    }
  };
  /** Enter, then the shell prints `output` and a new prompt. */
  const run = (output: string) => {
    recorder.input("\r");
    screen.print(`\n${output}${output ? "\n" : ""}${prompt}`);
  };
  const tick = (ms: number) => {
    now += ms;
  };
  screen.print(prompt);
  const commands = () => recorded.map((r) => r.command);
  return { screen, recorder, recorded, type, run, tick, commands };
}

/** A shell that marks its prompts, counted as the controller counts them. */
function marked() {
  const parts = setup("");
  const counter = new MarkCounter();
  const mark = (data: string) => parts.recorder.shellMark(data, counter.handle(data));
  const command = (keys: string, output: string, end: string | undefined) => {
    mark("A");
    parts.screen.print("$ ");
    mark("B");
    parts.type(keys);
    parts.recorder.input("\r");
    parts.screen.print("\n");
    mark("C");
    parts.screen.print(`${output}\n`);
    if (end) mark(end);
  };
  return { ...parts, mark, command, counter };
}

describe("CommandRecorder", () => {
  it("records each command with the output up to the next prompt", () => {
    const { recorder, recorded, type, run } = setup();
    type("ls -la");
    run("total 0\nfile");
    type("echo hi");
    run("hi");
    expect(recorded).toEqual([
      { command: "ls -la", output: "total 0\nfile", exit: null, startedMs: 1_000 },
    ]);
    recorder.flush();
    expect(recorded[1]).toMatchObject({ command: "echo hi", output: "hi" });
  });

  it("stamps when the command started, not when its output ended", () => {
    const { recorder, recorded, type, run, tick } = setup();
    type("deploy");
    tick(5_000);
    run("done");
    tick(8 * 60 * 60 * 1000);
    recorder.flush();
    expect(recorded[0]?.startedMs).toBe(6_000);
  });

  it("records a recalled command without its prompt", () => {
    const { screen, recorder, commands, run } = setup();
    recorder.input("\u001b[A");
    screen.redraw(`${PROMPT}git status`);
    run("clean");
    recorder.flush();
    expect(commands()).toEqual(["git status"]);
  });

  it("falls back to what follows the prompt when the screen was cleared", () => {
    const { screen, recorder, commands, type, run } = setup();
    type("ls");
    recorder.input("\u000c");
    screen.clear();
    screen.print(`${PROMPT}ls`);
    run("file");
    recorder.flush();
    expect(commands()).toEqual(["ls"]);
  });

  it("records the command a reverse search found", () => {
    const { screen, recorder, commands, run } = setup();
    recorder.input("\u0012");
    for (const key of "ssh") recorder.input(key);
    screen.redraw("(reverse-i-search)`ssh': ssh prod");
    run("");
    recorder.flush();
    expect(commands()).toEqual(["ssh prod"]);
  });

  it("joins continuation lines into one command with the output after the last", () => {
    const { screen, recorder, recorded, type } = setup();
    type("for i in 1 2; do");
    recorder.input("\r");
    screen.print("\n> ");
    type("echo $i");
    recorder.input("\r");
    screen.print("\n> ");
    type("done");
    recorder.input("\r");
    screen.print(`\n1\n2\n${PROMPT}`);
    recorder.flush();
    expect(recorded).toHaveLength(1);
    expect(recorded[0]).toMatchObject({
      command: "for i in 1 2; do\necho $i\ndone",
      output: "1\n2",
    });
  });

  it("takes a pasted command with lines from the paste", () => {
    const { screen, recorder, recorded } = setup();
    recorder.input("\u001b[200~echo a\necho b\u001b[201~");
    screen.print("echo a");
    screen.print("\n> echo b");
    recorder.input("\r");
    screen.print(`\na\nb\n${PROMPT}`);
    recorder.flush();
    expect(recorded[0]).toMatchObject({ command: "echo a\necho b", output: "a\nb" });
  });

  it("records each line of a paste that arrived without brackets", () => {
    const { screen, recorder, commands } = setup();
    recorder.input("echo one\recho two\r");
    screen.print(`echo one\none\n${PROMPT}echo two\ntwo\n${PROMPT}`);
    recorder.flush();
    expect(commands()).toEqual(["echo one", "echo two"]);
  });

  it("ends a command's output at a prompt where Ctrl+C dropped a line", () => {
    const { screen, recorder, recorded, type, run } = setup();
    type("true");
    run("");
    recorder.shellMark("D;0");
    type("foo");
    recorder.input("\u0003");
    screen.print(`^C\n${PROMPT}`);
    // The shell reports the dropped line too; it is not the command's.
    recorder.shellMark("D;130");
    type("pwd");
    run("/home/user");
    recorder.flush();
    expect(recorded[0]).toMatchObject({ command: "true", output: "", exit: 0 });
    expect(recorded.map((r) => r.command)).toEqual(["true", "pwd"]);
  });

  it("records a completed word whatever its case", () => {
    const { screen, recorder, commands, type, run } = setup();
    type("cd doc");
    recorder.input("\t");
    screen.redraw(`${PROMPT}cd Documents/`);
    run("");
    recorder.flush();
    expect(commands()).toEqual(["cd Documents/"]);
  });

  it("leaves a right prompt out of the command", () => {
    const { screen, recorder, commands, type, run } = setup();
    type("ls");
    screen.redraw(`${PROMPT}ls${" ".repeat(30)}[10:00]`);
    run("");
    recorder.flush();
    expect(commands()).toEqual(["ls"]);
  });

  it("records nothing typed at a REPL's prompt", () => {
    const { screen, recorder, commands, type } = setup();
    type("python3");
    recorder.input("\r");
    screen.print("\nPython 3.12\n>>> ");
    type("token = 'abc'");
    recorder.input("\r");
    screen.print("\n>>> ");
    type("exit()");
    recorder.input("\r");
    screen.print(`\n${PROMPT}`);
    recorder.flush();
    expect(commands()).toEqual(["python3"]);
  });

  it("records nothing that starts with a space, as bash's ignorespace", () => {
    const { recorder, commands, type, run } = setup();
    type(" export TOKEN=abc");
    run("");
    type("ls");
    run("");
    recorder.flush();
    expect(commands()).toEqual(["ls"]);
  });

  it("records nothing at a secret prompt or when the keys do not echo", () => {
    const { screen, recorder, recorded, type } = setup();
    type("sudo id");
    recorder.input("\r");
    screen.print("\n[sudo] password for alice: ");
    for (const key of "hunter2") recorder.input(key);
    recorder.input("\r");
    screen.print("\nuid=0(root)\n");
    // A prompt for a key, which does echo.
    screen.print("Enter API key: ");
    type("sk-live-abc");
    recorder.input("\r");
    screen.print(`\n${PROMPT}`);
    // No word to give it away, and echo off.
    type("read -s x");
    recorder.input("\r");
    screen.print("\n");
    for (const key of "s3cret") recorder.input(key);
    recorder.input("\r");
    screen.print(`\n${PROMPT}`);
    recorder.flush();
    const text = JSON.stringify(recorded);
    for (const secret of ["hunter2", "sk-live-abc", "s3cret"]) {
      expect(text).not.toContain(secret);
    }
    expect(recorded.map((r) => r.command)).toEqual(["sudo id", "read -s x"]);
    expect(recorded[0]?.output).toContain("uid=0(root)");
    // The echoed secret's line keeps its prompt only.
    expect(recorded[0]?.output).toContain("Enter API key: •••");
  });

  it("records nothing typed in a full-screen program", () => {
    const { screen, recorder, commands, type, run } = setup();
    screen.type = "alternate";
    for (const key of ":wq") recorder.input(key);
    recorder.input("\r");
    // The program exits; the shell's prompt is back as it was.
    screen.type = "normal";
    type("ls");
    run("");
    recorder.flush();
    expect(commands()).toEqual(["ls"]);
  });

  it("uses the shell's own marks when it sends them", () => {
    const { screen, recorder, recorded, type } = setup("");
    recorder.shellMark("A");
    screen.print("❯ ");
    recorder.shellMark("B");
    type("make test");
    recorder.input("\r");
    screen.print("\n");
    recorder.shellMark("C");
    screen.print("ok\nFAILED 1\n");
    recorder.shellMark("D;2");
    recorder.shellMark("A");
    screen.print("❯ ");
    expect(recorder.integrated).toBe(true);
    expect(recorded).toEqual([
      { command: "make test", output: "ok\nFAILED 1", exit: 2, startedMs: 1_000 },
    ]);
  });

  it("ends a wrapped last line at D even if a prompt replaces its last row before exit", () => {
    const { screen, recorder, recorded, type } = setup();
    type("check");
    recorder.input("\r");
    screen.print("\n");
    recorder.shellMark("C");
    screen.print("first\nlast result!");
    screen.wrap(6);
    // An old cell beyond the cursor is outside the command's output.
    screen.cursorX -= 1;
    recorder.shellMark("D");
    screen.redraw("next prompt$ ");
    expect(recorded).toHaveLength(0);
    recorder.flush("exit");
    expect(recorded).toMatchObject([
      { command: "check", output: "first\nlast result", exit: null },
    ]);
  });

  it("keeps the secret cut on a marked last row at exit", () => {
    const { screen, recorder, recorded, type } = setup();
    type("login");
    recorder.input("\r");
    screen.print("\n");
    recorder.shellMark("C");
    screen.print("Password: ");
    type("synthetic-answer");
    recorder.input("\r");
    recorder.shellMark("D;1");
    recorder.flush("exit");
    expect(recorded).toMatchObject([{ command: "login", output: "Password: •••", exit: 1 }]);
  });

  it("leaves an unsubmitted answer out of a marked last row at exit", () => {
    const { screen, recorder, recorded, type } = setup();
    type("login");
    recorder.input("\r");
    screen.print("\n");
    recorder.shellMark("C");
    screen.print("ready\nPassword: ");
    type("unfinished-answer");
    recorder.shellMark("D;1");
    recorder.flush("exit");
    expect(recorded).toMatchObject([{ command: "login", output: "ready", exit: 1 }]);
  });

  it.each([
    { newline: false, after: "", finish: "prompt" },
    { newline: true, after: "later output\n", finish: "prompt" },
    { newline: true, after: "later output\n", finish: "exit" },
    { newline: true, after: "later output\n", finish: "dispose" },
    { newline: false, after: "\n", finish: "cancel" },
  ] as const)("ends at D before $finish (newline $newline)", ({ newline, after, finish }) => {
    const { screen, recorder, recorded, type } = setup();
    type("check");
    recorder.input("\r");
    screen.print("\n");
    recorder.shellMark("C");
    screen.print("first\nlast" + (newline ? "\n" : ""));
    recorder.shellMark("D;3");
    screen.print(after);
    expect(recorded).toHaveLength(0);
    if (finish === "prompt") recorder.shellMark("A");
    else if (finish === "cancel") {
      screen.print(PROMPT);
      type("cancelled");
      recorder.input("\u0003");
      recorder.shellMark("D;130");
    } else recorder.flush(finish);
    expect(recorded).toMatchObject([{ command: "check", output: "first\nlast", exit: 3 }]);
  });

  it.each([true, false])("cuts a wrapped interrupted answer (marks %s)", (marks) => {
    const { screen, recorder, recorded, type } = setup();
    if (marks) recorder.shellMark("B");
    type("login");
    recorder.input("\r");
    screen.print("\n");
    if (marks) recorder.shellMark("C");
    screen.print("ready\nAPI key: ");
    type("synthetic-answer");
    screen.wrap(12);
    recorder.input("\u0003");
    screen.print("^C");
    if (marks) recorder.shellMark("D;130");
    else screen.print("\n");
    recorder.flush("exit");
    expect(recorded).toMatchObject([
      { command: "login", output: "ready\nAPI key: •••", exit: marks ? 130 : null },
    ]);
  });

  it("keeps the first completion and drops all rows of a pending answer", () => {
    const { screen, recorder, recorded, type } = setup();
    type("login");
    recorder.input("\r");
    screen.print("\n");
    recorder.shellMark("C");
    screen.print("ready\nAPI key: ");
    type("synthetic-answer");
    screen.print("\n");
    recorder.shellMark("D;1");
    screen.print("later output\n");
    recorder.shellMark("D;0");
    recorder.shellMark("A");
    expect(recorded).toMatchObject([{ command: "login", output: "ready", exit: 1 }]);
  });

  it.each(["exit", "discard", "dispose"] as const)(
    "bounds the live markers across repeated interrupts and releases them on %s",
    (finish) => {
      const { screen, recorder, recorded, type } = setup();
      recorder.shellMark("B");
      type("login");
      recorder.input("\r");
      screen.print("\n");
      recorder.shellMark("C");
      screen.print("ready\nAPI key: ");
      const live = () => screen.markers.filter((marker) => marker.line >= 0).length;
      const initial = live();
      for (let i = 0; i < 2000; i += 1) {
        recorder.input("x");
        recorder.input("\u0003");
      }
      expect(live()).toBeLessThanOrEqual(initial + 1);
      screen.print("\nlate echo");
      recorder.shellMark("D;130");
      if (finish === "exit") recorder.flush("exit");
      else recorder[finish]();
      expect(live()).toBe(0);
      expect(recorded.map((entry) => entry.output)).toEqual(
        finish === "exit" ? ["ready\nAPI key: •••"] : [],
      );
    },
  );

  it.each([true, false])("includes safe output without a newline or D on exit (C %s)", (withC) => {
    const { screen, recorder, recorded, type } = setup();
    type("exec printf last");
    recorder.input("\r");
    screen.print("\n");
    if (withC) recorder.shellMark("C");
    screen.print("first\nlast");
    recorder.flush("exit");
    expect(recorded).toMatchObject([
      { command: "exec printf last", output: "first\nlast", exit: null },
    ]);
  });

  it.each([false, true])(
    "limits rows and markers across many answers (scrollback trim %s)",
    (trim) => {
      const { screen, recorder, recorded, type } = setup();
      recorder.shellMark("B");
      type("questions");
      recorder.input("\r");
      screen.print("\n");
      recorder.shellMark("C");
      for (let n = 0; n < 2002; n += 1) {
        screen.print("Next? ");
        type("y");
        recorder.input("\r");
        screen.print("\n");
        if (trim && screen.rows.length > 10) screen.trim(1);
      }
      expect(screen.markers.filter((marker) => marker.line >= 0).length).toBeLessThanOrEqual(3);
      recorder.shellMark("D;0");
      recorder.flush("exit");
      expect(screen.markers.filter((marker) => marker.line >= 0)).toHaveLength(0);
      expect(recorded[0]?.output.split("\n")).toEqual(Array<string>(2000).fill("Next? •••"));
    },
  );

  it("never appends a mask beyond the output character limit", () => {
    const { screen, recorder, recorded, type } = setup();
    type("login");
    recorder.input("\r");
    const limit = 68 * 1024;
    screen.rows.push({ text: "x".repeat(limit), wrapped: false });
    screen.print("\nAPI key: ");
    recorder.input("482601\r");
    recorder.flush("exit");
    expect(recorded[0]?.output).toBe("x".repeat(limit));
  });

  it.each(["482601", "482601^C", "again: 482601", "again: abcd", "y"])(
    "checks every previous answer before recording %s",
    (copy) => {
      const { screen, recorder, recorded, type } = setup();
      type("login");
      recorder.input("\r");
      screen.print("\nAPI key: ");
      for (const [answer, next] of [
        ["482601", "Code: "],
        ["abcd", "Continue? "],
        ["y", "denied\n"],
      ] as const) {
        type(answer);
        recorder.input("\r");
        screen.print("\n" + next);
      }
      screen.print(copy);
      recorder.shellMark("D;1");
      recorder.flush("exit");
      expect(recorded[0]?.output).toBe("API key: •••\nCode: •••\nContinue? •••\ndenied");
    },
  );

  it("does not freeze a clipped earlier echo as the next prompt", () => {
    const { screen, recorder, recorded, type } = setup();
    type("login");
    recorder.input("\r");
    screen.print("\nAPI key: ");
    type("482601");
    recorder.input("\r");
    screen.print("\nContinue? ");
    type("y");
    recorder.input("\r");
    screen.print("\n482601");
    screen.cursorX -= 1;
    recorder.input("x\r");
    recorder.flush("exit");
    expect(recorded[0]?.output).toBe("API key: •••\nContinue? •••");
  });

  it("checks a short echo at the cursor even when stale cells follow it", () => {
    const { screen, recorder, recorded, type } = setup();
    type("check");
    recorder.input("\r");
    screen.print("\nContinue? ");
    type("no");
    recorder.input("\r");
    screen.print("\nnothing");
    screen.cursorX = 2;
    recorder.flush("exit");
    expect(recorded[0]?.output).toBe("Continue? •••");
  });

  it.each([
    { overwrite: "done", cursor: 4, result: "done" },
    { overwrite: "482601", cursor: 5, result: "Input1: •••" },
  ])(
    "checks the entire overwrite before keeping $result after an interrupt",
    ({ overwrite, cursor, result }) => {
      const { screen, recorder, recorded, type } = setup();
      type("login");
      recorder.input("\r");
      screen.print("\nAPI key: ");
      type("482601");
      recorder.input("\r");
      screen.print("\nInput1: ");
      type("abcd");
      recorder.input("\u0003");
      screen.cursorX = 0;
      screen.print(overwrite);
      // The last digit coincides with a prompt cell just beyond the cursor.
      screen.cursorX = cursor;
      recorder.shellMark("D;1");
      recorder.flush("exit");
      expect(recorded[0]?.output).toBe("API key: •••\n" + result);
    },
  );

  it("keeps the result between a wrapped hidden login and the next question", () => {
    const { screen, recorder, recorded, type } = setup();
    type("login");
    recorder.input("\r");
    screen.print("\n[sudo] password for alice: ");
    screen.wrap(12);
    recorder.input("482601\r");
    screen.print("\naccepted\nAPI key: ");
    type("abcd");
    recorder.input("\r");
    screen.print("\ndenied\n482601");
    recorder.flush("exit");
    expect(recorded[0]?.output).toBe(
      "[sudo] password for alice: •••\naccepted\nAPI key: •••\ndenied",
    );
  });

  it.each([
    { text: ".....100%", done: false, newline: false },
    { text: ".....99%", done: false, newline: false },
    { text: ".....100%", done: true, newline: false },
    { text: ".....100%", done: false, newline: true },
    { text: "%", done: true, newline: false },
  ])(
    "uses the logical line at a percent prompt ($text, D $done, LF $newline)",
    ({ text, done, newline }) => {
      const { screen, recorder, recorded, type } = setup("% ");
      type("check");
      recorder.input("\r");
      screen.print("\n");
      recorder.shellMark("C");
      screen.print(text);
      screen.wrap(8);
      if (newline) screen.print("\n");
      if (done) recorder.shellMark("D;0");
      recorder.flush("exit");
      expect(recorded[0]?.output).toBe(text);
    },
  );

  it.each(["% ", "%", "dev% ", "dev%"])(
    "excludes the actual shell prompt %j on an unmarked exit",
    (prompt) => {
      const { screen, recorder, recorded, type } = setup(prompt);
      type("check");
      recorder.input("\r");
      screen.print("\n");
      recorder.shellMark("C");
      screen.print("ready\n" + prompt);
      recorder.flush("exit");
      expect(recorded[0]?.output).toBe("ready");
    },
  );

  it.each(["482601", "denied"])("checks a wrapped copy beyond the cursor row for %s", (tail) => {
    const { screen, recorder, recorded, type } = setup();
    type("login");
    recorder.input("\r");
    screen.print("\nAPI key: ");
    type("482601");
    recorder.input("\r");
    screen.print("\n..." + tail);
    screen.wrap(6);
    screen.cursorRow = screen.rows.length - 2;
    screen.cursorX = 6;
    recorder.shellMark("D;0");
    recorder.flush("exit");
    expect(recorded[0]?.output).toBe("API key: •••" + (tail === "denied" ? "\n...den" : ""));
  });

  it("stops safely at the distinct answer limit without evicting an earlier answer", () => {
    const { screen, recorder, recorded, type } = setup();
    type("questions");
    recorder.input("\r");
    for (let i = 0; i < 100; i += 1) {
      screen.print("\nCode: ");
      type("value-" + i);
      recorder.input("\r");
    }
    screen.print("\nvalue-0");
    recorder.flush("exit");
    expect(recorded[0]?.output).toBe(Array<string>(9).fill("Code: •••").join("\n"));
    expect(screen.markers.filter((marker) => marker.line >= 0)).toHaveLength(0);
  });

  it("does not treat an edited or erased answer as an empty Enter", () => {
    const { screen, recorder, recorded, type } = setup();
    type("login");
    recorder.input("\r");
    screen.print("\nAPI key: ");
    recorder.input("482601");
    recorder.input("\u0015");
    recorder.input("\r");
    screen.print("\n482601");
    recorder.flush("exit");
    expect(recorded[0]?.output).toBe("API key: •••");
  });

  it.each(["no", "no^C", "again: no"])("still cuts a repeated short answer %s", (copy) => {
    const { screen, recorder, recorded, type } = setup();
    type("check");
    recorder.input("\r");
    screen.print("\nContinue? ");
    type("no");
    recorder.input("\r");
    screen.print("\nnothing to do\nfinished\n" + copy);
    recorder.flush("exit");
    expect(recorded[0]?.output).toBe("Continue? •••\nnothing to do\nfinished");
  });

  it.each(["1", "1^C", "again: 1"])("still cuts a standalone numeric answer %s", (copy) => {
    const { screen, recorder, recorded, type } = setup();
    type("check");
    recorder.input("\r");
    screen.print("\nChoose: ");
    type("1");
    recorder.input("\r");
    screen.print("\nupdated 12 files\nfinished\n" + copy);
    recorder.flush("exit");
    expect(recorded[0]?.output).toBe("Choose: •••\nupdated 12 files\nfinished");
  });

  it.each(["48260", "4826", "again: 48260", "482601", "482601^C"])(
    "protects a delayed copy of a hidden answer (%s) after a result",
    (copy) => {
      const { screen, recorder, recorded, type } = setup();
      type("sudo id");
      recorder.input("\r");
      screen.print("\n[sudo] password for alice: ");
      recorder.input("482601\r");
      screen.print("\nuid=0(root)\n" + copy);
      recorder.flush("exit");
      expect(recorded[0]?.output).toBe("[sudo] password for alice: •••\nuid=0(root)");
    },
  );

  it.each([false, true])(
    "keeps a hidden login's result when the next unmarked command starts (wrapped %s)",
    (wrapped) => {
      const { screen, recorder, recorded, type, run } = setup();
      const result = "uid=0(root) gid=0(root)";
      type("sudo id");
      recorder.input("\r");
      screen.print("\n[sudo] password for alice: ");
      recorder.input("482601\r");
      screen.print("\n" + result);
      // Rows of 10 split the result inside words, never at its space.
      if (wrapped) screen.wrap(10);
      screen.print("\n" + PROMPT);
      type("pwd");
      run("/work");
      recorder.flush("exit");
      expect(recorded).toMatchObject([
        { command: "sudo id", output: "[sudo] password for alice: •••\n" + result },
        { command: "pwd", output: "/work" },
      ]);
    },
  );

  it.each([
    { echo: "482601", wrap: undefined },
    { echo: "again: 482601", wrap: undefined },
    { echo: "....482601", wrap: 7 },
    { echo: "uid=0(root) 482601", wrap: 15 },
  ])(
    "does not resume at the next unmarked prompt after a delayed hidden echo $echo (wrap $wrap)",
    ({ echo, wrap }) => {
      const { screen, recorder, recorded, type, run } = setup();
      type("sudo id");
      recorder.input("\r");
      screen.print("\n[sudo] password for alice: ");
      recorder.input("482601\r");
      screen.print("\nuid=0(root)\n" + echo);
      // The copy spans the wrap: no single row holds the whole answer.
      if (wrap) screen.wrap(wrap);
      screen.print("\n" + PROMPT);
      type("pwd");
      run("/work");
      expect(recorded).toMatchObject([
        { command: "sudo id", output: "[sudo] password for alice: •••" },
      ]);
    },
  );

  it("never restarts at row zero if the command and output markers disappear", () => {
    const { screen, recorder, recorded, type } = setup();
    screen.print("private\nprivate heading\n" + PROMPT);
    type("check");
    recorder.input("\r");
    screen.print("\n");
    recorder.shellMark("C");
    for (const marker of screen.markers) marker.dispose();
    screen.redraw("denied");
    recorder.flush("exit");
    expect(recorded[0]?.output).toBe("");
  });

  it.each(["\r", "\u0003", ""])(
    "excludes an answer redrawn above its original prompt before exit after %j",
    (end) => {
      const { screen, recorder, recorded, type } = setup();
      type("login");
      recorder.input("\r");
      screen.print("\nready\nAPI key: ");
      recorder.input("482601");
      if (end) recorder.input(end);
      screen.rows[1]!.text = "482601";
      screen.print("\n");
      recorder.flush("exit");
      expect(recorded).toMatchObject([
        { command: "login", output: end ? "ready\nAPI key: •••" : "ready" },
      ]);
    },
  );

  it("does not carry an unfinished answer into the next unmarked prompt", () => {
    const { screen, recorder, recorded, type, run } = setup();
    type("login");
    recorder.input("\r");
    screen.print("\nready\nAPI key: ");
    type("synthetic-answer");
    recorder.shellMark("D;1");
    screen.print("\n" + PROMPT);
    type("pwd");
    run("/work");
    recorder.flush("exit");
    expect(recorded).toMatchObject([
      { command: "login", output: "ready", exit: 1 },
      { command: "pwd", output: "/work", exit: null },
    ]);
  });

  it.each([true, false])(
    "keeps a moved answer out even after another input (early echo %s)",
    (early) => {
      const { screen, recorder, recorded, type } = setup();
      type("login");
      recorder.input("\r");
      screen.print("\nready\nAPI key: ");
      recorder.shellMark("C");
      recorder.input("482601");
      if (early) screen.print("482601");
      recorder.input("\r");
      screen.redraw("API key: ");
      screen.print("\n482601");
      recorder.input("x");
      recorder.input("\u0003");
      recorder.shellMark("D;130");
      recorder.flush("exit");
      expect(recorded).toMatchObject([{ command: "login", output: "API key: •••", exit: 130 }]);
    },
  );

  it.each(["API key: ", "[sudo] password for alice: "])(
    "does not assume that %s disabled echo when the answer appears on a later row",
    (prompt) => {
      const { screen, recorder, recorded, type } = setup();
      type("login");
      recorder.input("\r");
      screen.print("\n" + prompt);
      recorder.input("482601\r");
      screen.print("\n482601");
      recorder.flush("exit");
      expect(recorded).toMatchObject([{ command: "login", output: prompt + "•••" }]);
    },
  );

  it.each(["******", "status", "482", "", "482601"])(
    "does not accept %j in place of the expected echo before a moved answer",
    (prefix) => {
      const { screen, recorder, recorded, type } = setup();
      type("login");
      recorder.input("\r");
      screen.print("\nAPI key: ");
      recorder.input("482601\r");
      screen.print(prefix + "\n482601");
      recorder.shellMark("D;1");
      recorder.flush("exit");
      expect(recorded).toMatchObject([{ command: "login", output: "API key: •••" }]);
    },
  );

  it.each(["482601", "482601^C", "again: 482601"])(
    "does not resume across a delayed password echo %s followed by another question",
    (echo) => {
      const { screen, recorder, recorded, type } = setup();
      type("login");
      recorder.input("\r");
      screen.print("\n[sudo] password for alice: ");
      recorder.input("482601\r");
      screen.print("\n" + echo + "\nAPI key: ");
      type("y");
      recorder.input("\r");
      recorder.shellMark("D;1");
      recorder.flush("exit");
      expect(recorded.map((entry) => entry.output)).toEqual(["[sudo] password for alice: •••"]);
    },
  );

  it.each([
    { reason: "exit", tail: "progress 100%", expected: "first\nprogress 100%" },
    { reason: "exit", tail: "Password: ", expected: "first" },
    { reason: "exit", tail: ">>> ", expected: "first" },
    { reason: "disconnect", tail: "partial", expected: "first" },
    { reason: "dispose", tail: "partial", expected: "first" },
  ] as const)("ends at the safe boundary on $reason with $tail", ({ reason, tail, expected }) => {
    const { screen, recorder, recorded, type } = setup();
    type("check");
    recorder.input("\r");
    screen.print("\nfirst\n" + tail);
    recorder.flush(reason);
    expect(recorded).toMatchObject([{ command: "check", output: expected }]);
  });

  it("forgets a frozen excerpt when recording is disabled before the next prompt", () => {
    const { screen, recorder, recorded, type } = setup();
    type("private");
    recorder.input("\r");
    screen.print("\nprivate output");
    recorder.shellMark("D;1");
    recorder.discard();
    recorder.shellMark("A");
    screen.print("\n" + PROMPT);
    type("public");
    recorder.input("\r");
    screen.print("\nvisible");
    recorder.shellMark("D;0");
    recorder.flush("exit");
    expect(recorded).toMatchObject([{ command: "public", output: "visible", exit: 0 }]);
  });

  it("does not read an excerpt for a command that history declined", () => {
    const screen = new FakeScreen();
    const getLine = vi.fn<Screen["getLine"]>((row) => screen.screen().getLine(row));
    const recorder = new CommandRecorder({
      screen: () => ({ ...screen.screen(), getLine }),
      mark: () => screen.mark(),
      beginRecord: () => undefined,
      now: () => 0,
    });
    screen.print(PROMPT);
    recorder.input("private\r");
    screen.print("\n");
    recorder.shellMark("C");
    screen.print("private output");
    const markers = screen.markers.length;
    getLine.mockClear();
    recorder.shellMark("D;0");
    recorder.shellMark("A");
    recorder.flush("exit");
    expect(getLine).not.toHaveBeenCalled();
    expect(screen.markers).toHaveLength(markers);
  });

  it("keeps the cut when a secret prompt resembles a shell and echo follows Ctrl+C", () => {
    const { screen, recorder, recorded, type } = setup();
    type("login");
    recorder.input("\r");
    screen.print("\nAPI key> ");
    recorder.input("synthetic-answer");
    recorder.input("\u0003");
    screen.print("synthetic-answer^C");
    recorder.shellMark("D;130");
    recorder.flush("exit");
    expect(recorded).toMatchObject([{ command: "login", output: "API key> •••", exit: 130 }]);
  });

  it("clips a cut to D when the program rewinds over its prompt", () => {
    const { screen, recorder, recorded, type } = setup();
    type("login");
    recorder.input("\r");
    screen.print("\nPassword: ");
    type("synthetic-answer");
    recorder.input("\u0003");
    screen.cursorX = 0;
    screen.print("done");
    recorder.shellMark("D;1");
    recorder.shellMark("A");
    expect(recorded).toMatchObject([{ command: "login", output: "done", exit: 1 }]);
  });

  it.each([
    { mark: "D;0", reason: "dispose", last: "possible prompt$ " },
    { mark: undefined, reason: "exit", last: "user@box:/tmp$ " },
  ] as const)("still excludes the cursor line on $reason with $mark", ({ mark, reason, last }) => {
    const { screen, recorder, recorded, type } = setup();
    type("check");
    recorder.input("\r");
    screen.print("\n");
    recorder.shellMark("C");
    screen.print("first\n" + last);
    if (mark) recorder.shellMark(mark);
    recorder.flush(reason);
    expect(recorded).toMatchObject([{ command: "check", output: "first" }]);
  });

  it.each([
    { marks: false, prompt: PROMPT, last: "progress 100% ", output: "first\nprogress 100%" },
    { marks: false, prompt: PROMPT, last: "user@box:/tmp$ ", output: "first" },
    { marks: false, prompt: PROMPT, last: "total: 5 $ ", output: "first\ntotal: 5 $" },
    { marks: false, prompt: "dev% ", last: "progress 100% ", output: "first\nprogress 100%" },
    { marks: false, prompt: "% ", last: "progress 100% ", output: "first\nprogress 100%" },
    { marks: false, prompt: "dev% ", last: "device 100% ", output: "first\ndevice 100%" },
    { marks: false, prompt: "dev% ", last: "dev/tmp% ", output: "first\ndev/tmp%" },
    { marks: false, prompt: "alice@mac ~ % ", last: "alice@mac /tmp % ", output: "first" },
    {
      marks: false,
      prompt: "alice@mac ~ % ",
      last: "alice@mac 100% ",
      output: "first\nalice@mac 100%",
    },
    { marks: false, prompt: "~ % ", last: "/tmp % ", output: "first\n/tmp %" },
    { marks: true, prompt: PROMPT, last: "progress 100% ", output: "first\nprogress 100%" },
    { marks: true, prompt: PROMPT, last: "total: 5 $ ", output: "first\ntotal: 5 $" },
  ])(
    "checks the known prompt $prompt before dropping $last on exit (marks $marks)",
    ({ marks, prompt, last, output }) => {
      const { screen, recorder, recorded, type } = setup(prompt);
      if (marks) recorder.shellMark("B");
      type("check");
      recorder.input("\r");
      screen.print("\n");
      if (marks) recorder.shellMark("C");
      screen.print("first\n" + last);
      recorder.flush("exit");
      expect(recorded).toMatchObject([{ command: "check", output }]);
    },
  );

  it("an empty Enter ends the output of the command before it", () => {
    const { recorder, recorded, type, run } = setup();
    type("date");
    run("Thu");
    recorder.input("\r");
    expect(recorded).toEqual([{ command: "date", output: "Thu", exit: null, startedMs: 1_000 }]);
  });

  it("ignores replies the terminal sends while a command runs", () => {
    const { screen, recorder, commands, type } = setup();
    type("bat file");
    recorder.input("\r");
    screen.print("\n");
    recorder.input("\u001b]11;rgb:0000/0000/0000\u001b\\");
    recorder.input("\u001b[I");
    screen.print(`contents\n${PROMPT}`);
    type("ls");
    recorder.input("\r");
    screen.print(`\nfile\n${PROMPT}`);
    recorder.flush();
    expect(commands()).toEqual(["bat file", "ls"]);
  });

  it("keeps answers to a running program out of commands and output", () => {
    const { screen, recorder, recorded, type } = setup();
    type("apt install foo");
    recorder.input("\r");
    screen.print("\nDo you want to continue? [Y/n] ");
    type("y");
    recorder.input("\r");
    screen.print("\nunpacking...\n");
    type("cat > notes");
    recorder.input("\r");
    screen.print(`\n${PROMPT}`);
    recorder.flush();
    expect(recorded.map((r) => r.command)).toEqual(["apt install foo"]);
    expect(recorded[0]?.output).toBe("Do you want to continue? [Y/n] •••\nunpacking...\n•••");
  });

  it("never records a password pasted with a newline at a hidden prompt", () => {
    const { screen, recorder, recorded, type } = setup();
    type("sudo id");
    recorder.input("\r");
    screen.print("\n[sudo] password for alice: ");
    recorder.input("hunter2\r");
    screen.print("\nuid=0(root)\n");
    type("ls");
    recorder.input("\r");
    screen.print(`\n${PROMPT}`);
    recorder.flush();
    expect(JSON.stringify(recorded)).not.toContain("hunter2");
    expect(recorded.map((r) => r.command)).toEqual(["sudo id"]);
  });

  it("cuts every row of an echoed secret that wrapped", () => {
    const { screen, recorder, recorded, type } = setup();
    type("aws configure");
    recorder.input("\r");
    screen.print("\nAWS Secret Access Key [None]: ");
    type("wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEYzz");
    screen.wrap(40);
    recorder.input("\r");
    screen.print(`\n${PROMPT}`);
    recorder.flush();
    expect(recorded[0]?.output).toBe("AWS Secret Access Key [None]: •••");
  });

  it("does not take a token typed under a prompt without a keyword for a command", () => {
    const { screen, recorder, recorded, type } = setup();
    type("./setup.sh");
    recorder.input("\r");
    screen.print("\nPaste your deploy token below\n");
    type("ghp_abcdef123456");
    recorder.input("\r");
    screen.print(`\ndone\n${PROMPT}`);
    recorder.flush();
    expect(JSON.stringify(recorded)).not.toContain("ghp_abcdef123456");
    expect(recorded.map((r) => r.command)).toEqual(["./setup.sh"]);
  });

  it("with shell marks, input typed while a command runs is not a command", () => {
    const { screen, recorder, recorded, type } = setup("");
    recorder.shellMark("A");
    screen.print("$ ");
    recorder.shellMark("B");
    type("sleep 5");
    recorder.input("\r");
    screen.print("\n");
    recorder.shellMark("C");
    type("ls");
    recorder.input("\r");
    screen.print("\n");
    recorder.shellMark("D;0");
    recorder.shellMark("A");
    expect(recorded).toEqual([{ command: "sleep 5", output: "•••", exit: 0, startedMs: 1_000 }]);
  });

  it("Ctrl+C at an empty prompt ends the output of the command before it", () => {
    const { screen, recorder, recorded, type, run } = setup();
    type("ls");
    run("f");
    recorder.input("\u0003");
    screen.print(`^C\n${PROMPT}`);
    type("pwd");
    run("/");
    expect(recorded[0]).toMatchObject({ command: "ls", output: "f" });
  });

  it("keeps lines typed into a program with a `>` prompt out of commands", () => {
    for (const [program, banner, prompt, line] of [
      ["node", "Welcome to Node.js", "> ", "process.env.TOKEN"],
      ["sftp prod", "Connected to prod.", "sftp> ", "put secret.txt"],
      ["redis-cli -h db", "", "db:6379> ", "AUTH hunter2"],
      ["./activate", "", "Enter license key> ", "LIC-12345-SECRET"],
    ] as const) {
      const { screen, recorder, recorded, type } = setup();
      type(program);
      recorder.input("\r");
      screen.print(`\n${banner}${banner ? "\n" : ""}${prompt}`);
      type(line);
      recorder.input("\r");
      screen.print(`\n${prompt}`);
      type(".exit");
      recorder.input("\r");
      screen.print(`\n${PROMPT}`);
      recorder.flush();
      expect({ program, commands: recorded.map((r) => r.command) }).toEqual({
        program,
        commands: [program],
      });
      expect(JSON.stringify(recorded)).not.toContain(line);
    }
  });

  it("with shell marks, joins a command's continuation lines", () => {
    for (const secondary of [undefined, "A;k=s"]) {
      const { screen, recorder, recorded, type } = setup("");
      recorder.shellMark("A");
      screen.print("$ ");
      recorder.shellMark("B");
      type("echo 'a");
      recorder.input("\r");
      screen.print("\n");
      if (secondary) recorder.shellMark(secondary);
      screen.print("> ");
      if (secondary) recorder.shellMark("B");
      type("b'");
      recorder.input("\r");
      screen.print("\n");
      recorder.shellMark("C");
      screen.print("a\nb\n");
      recorder.shellMark("D;0");
      recorder.shellMark("A");
      expect({ secondary, recorded }).toMatchObject({
        secondary,
        recorded: [{ command: "echo 'a\nb'", output: "a\nb", exit: 0, startedMs: 1_000 }],
      });
    }
  });

  it("cuts a secret's rows that wrapped when the terminal narrowed", () => {
    const { screen, recorder, recorded, type } = setup();
    type("aws configure");
    recorder.input("\r");
    screen.print("\nAWS Secret Access Key [None]: ");
    type("wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEY");
    recorder.input("\r");
    const secretRow = screen.rows.length - 1;
    screen.print("\nDefault region name [None]: ");
    screen.reflow(secretRow, 30);
    screen.print(`\n${PROMPT}`);
    recorder.flush();
    expect(JSON.stringify(recorded)).not.toContain("EXAMPLEKEY");
    expect(recorded[0]?.output).toBe(
      "AWS Secret Access Key [None]: •••\nDefault region name [None]:",
    );
  });

  it("cuts a wrapped secret when Enter came with the cursor on its first row", () => {
    const { screen, recorder, recorded, type } = setup();
    type("read -e -p 'Value for API: ' v");
    recorder.input("\r");
    screen.print("\nValue for API: ");
    type("wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEYzzzz");
    screen.wrap(30);
    screen.cursorRow = screen.rows.length - 2;
    recorder.input("\u001b[H");
    recorder.input("\r");
    screen.cursorRow = undefined;
    screen.print(`\n${PROMPT}`);
    recorder.flush();
    expect(JSON.stringify(recorded)).not.toContain("EXAMPLEKEY");
  });

  it("cuts a wrapped secret whose first row left the scrollback", () => {
    const { screen, recorder, recorded, type } = setup();
    type("aws configure");
    recorder.input("\r");
    screen.print("\nAWS Secret Access Key [None]: ");
    type("wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEYTAILTAILTAIL");
    screen.wrap(30);
    recorder.input("\r");
    screen.print("\nok1\nok2\n");
    // Everything up to the secret's first row scrolled away.
    screen.trim(screen.rows.findIndex((r) => r.text.startsWith("AWS")) + 1);
    screen.print(PROMPT);
    recorder.flush();
    expect(JSON.stringify(recorded)).not.toContain("TAIL");
    expect(recorded[0]?.output).toBe("ok1\nok2");
  });

  it("goes on recording when the prompt changes after a venv or a cd", () => {
    const { screen, recorder, commands, type } = setup("~/src$ ");
    type("source .venv/bin/activate");
    recorder.input("\r");
    screen.print("\n(.venv) ~/src$ ");
    type("cd /etc");
    recorder.input("\r");
    screen.print("\n(.venv) /etc$ ");
    type("pytest");
    recorder.input("\r");
    screen.print("\n3 passed\n(.venv) /etc$ ");
    recorder.flush();
    expect(commands()).toEqual(["source .venv/bin/activate", "cd /etc", "pytest"]);
  });

  it("reads the screen when the shell marks prompts with A only", () => {
    const { screen, recorder, commands, type } = setup("");
    for (const command of ["ls", "pwd"]) {
      recorder.shellMark("A");
      screen.print("$ ");
      type(command);
      recorder.input("\r");
      screen.print("\nout\n");
    }
    recorder.shellMark("A");
    expect(commands()).toEqual(["ls", "pwd"]);
  });

  it("with A and B but no C, lines typed into a REPL are not the command", () => {
    const { screen, recorder, recorded, type } = setup("");
    recorder.shellMark("A");
    screen.print("$ ");
    recorder.shellMark("B");
    type("python3");
    recorder.input("\r");
    screen.print("\n>>> ");
    type("db.connect(password='hunter2')");
    recorder.input("\r");
    screen.print("\n>>> ");
    type("exit()");
    recorder.input("\r");
    screen.print("\n");
    recorder.shellMark("A");
    expect(recorded.map((r) => r.command)).toEqual(["python3"]);
    expect(JSON.stringify(recorded)).not.toContain("hunter2");
  });

  describe("numbers each command as the backend does, for its full output", () => {
    it("claims by the number the marks gave and the status the end carried", () => {
      const { recorded, mark, command } = marked();
      command("make", "ok", "D;2");
      command("ls", "file", "D;0");
      mark("A");
      expect(recorded.map((r) => r.mark)).toEqual([
        { ordinal: 1, exit: 2 },
        { ordinal: 2, exit: 0 },
      ]);
    });

    it("keeps counting where the marks are not the recorder's to read", () => {
      const { recorder, recorded, mark, command } = marked();
      // A command the recorder never saw start, as one sent by a snippet's
      // automation before the pane recorded: the backend numbered it all the same.
      mark("A");
      mark("B");
      mark("C");
      mark("D;0");
      command("whoami", "me", "D;0");
      mark("A");
      recorder.flush();
      expect(recorded.map((r) => [r.command, r.mark])).toEqual([
        ["whoami", { ordinal: 2, exit: 0 }],
      ]);
    });

    it("ends a command at the next prompt with no status, as the backend does", () => {
      const { recorded, mark, command } = marked();
      command("true", "", undefined);
      mark("A");
      expect(recorded[0]?.mark).toEqual({ ordinal: 1, exit: null });
    });

    it("claims nothing for a command the marks did not number", () => {
      const { recorded, mark, screen, type, recorder } = marked();
      // A C with no B before it starts nothing, there or in the backend.
      mark("A");
      screen.print("$ ");
      type("date");
      recorder.input("\r");
      mark("C");
      mark("D;0");
      mark("A");
      expect(recorded.map((r) => r.command)).toEqual(["date"]);
      expect(recorded[0]).not.toHaveProperty("mark");
    });

    it("claims nothing when two commands ran under one", () => {
      const { recorded, mark, command, screen } = marked();
      command("screen", "", undefined);
      // A shell inside the full-screen program: its prompt ends the backend's
      // command and numbers another while the recorder still runs this one.
      screen.type = "alternate";
      mark("A");
      mark("B");
      mark("C");
      mark("D;0");
      screen.type = "normal";
      mark("A");
      expect(recorded.map((r) => r.command)).toEqual(["screen"]);
      expect(recorded[0]).not.toHaveProperty("mark");
    });

    it("ends a command the session ended in, with no status", () => {
      const { recorder, recorded, command } = marked();
      command("tail -f log", "line", undefined);
      recorder.flush();
      expect(recorded[0]?.mark).toEqual({ ordinal: 1, exit: null });
    });

    it("claims nothing for a command whose end may be unread", () => {
      const { recorder, recorded, command } = marked();
      command("make", "building", undefined);
      recorder.flush("dispose", false);
      expect(recorded.map((r) => r.command)).toEqual(["make"]);
      expect(recorded[0]).not.toHaveProperty("mark");
    });

    it("records as before without the counter", () => {
      const { recorder, recorded, screen, type } = setup("");
      recorder.shellMark("A");
      recorder.shellMark("B");
      type("pwd");
      recorder.input("\r");
      screen.print("\n");
      recorder.shellMark("C");
      recorder.shellMark("D;0");
      recorder.shellMark("A");
      expect(recorded[0]).not.toHaveProperty("mark");
    });
  });
});
