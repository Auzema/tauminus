// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { clearMocks, mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import "@/app/styles.css";
import { Workbench } from "@/app/workbench.ts";
import { TerminalView } from "@/features/terminal/TerminalView.tsx";
import { optimizeWebKitScrollback } from "@/features/terminal/webkit-scrollback.ts";
import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { fakeHosts } from "./fake-hosts.ts";
import { fakeSettings } from "./fake-settings.ts";
import { fakeVault } from "./fake-vault.ts";
import { tauriHistory } from "./history.ts";
import type { SessionClient, SessionEvents, SessionSpec } from "./sessions.ts";

const prompt = "\x1b]133;A\x07$ \x1b]133;B\x07";
const encoder = new TextEncoder();

describe("History on session exit", () => {
  let app: Workbench;
  afterEach(() => {
    app.dispose();
    clearMocks();
  });

  async function open(
    kind: "local" | "host" | "telnet",
    initialPrompt = prompt,
    scrollback?: number,
  ) {
    const entries: unknown[] = [];
    mockIPC((command, args) => {
      if (command !== "history_record" || !args || !("entry" in args)) {
        throw new Error("Expected a History record");
      }
      entries.push(args["entry"]);
      return "stored";
    });
    const connections: SessionEvents[] = [];
    const writes: string[] = [];
    const sessions: SessionClient = {
      async open(_spec, _size, events) {
        connections.push(events);
        return {
          id: String(connections.length),
          write: async (data) => {
            writes.push(data);
          },
          writeBytes: async () => {},
          resize: async () => {},
          acknowledge: async () => {},
          close: async () => {},
        };
      },
    };
    const hosts = fakeHosts();
    const settings = fakeSettings();
    if (scrollback !== undefined) await settings.set("terminal.scrollback", scrollback);
    const hostId = (await hosts.saveHost({ label: "box", address: "box.test", tags: [] })).hosts[0]!
      .id;
    app = new Workbench({
      sessions,
      hosts,
      settings,
      history: tauriHistory,
      vault: fakeVault(),
      userAgent: "test",
      storage: localStorage,
      root: document.documentElement,
      clipboard: undefined,
    });
    await app.settings.load();
    await app.hosts.load();
    const host = kind === "local" ? null : hostId;
    const spec: SessionSpec =
      kind === "local"
        ? { kind, project: "home" }
        : kind === "telnet"
          ? { kind, hostId, label: "box" }
          : {
              kind,
              hostId,
              label: "box",
              target: {
                destination: { user: "ops", host: "box.test", port: 22 },
                route: { kind: "direct" },
              },
            };
    app.workspace.newTab({ ...HOME_TERMINAL, host }, spec);
    const pane = app.activeController()!;
    await render(<TerminalView controller={pane} className="h-[300px] w-[600px]" />);
    await vi.waitFor(() => expect(pane.status.kind).toBe("running"));
    let total = 0;
    const show = async (text: string) => {
      const data = encoder.encode(text);
      total += data.length;
      connections.at(-1)!.onOutput(data);
      await vi.waitFor(() => expect(pane.outputSettled).toBe(true));
    };
    const exitBefore = async (text: string) => {
      connections.at(-1)!.onExit(0, false, total + encoder.encode(text).length);
      expect(entries).toEqual([]);
      await show(text);
      await vi.waitFor(() => expect(entries).toHaveLength(1));
    };
    const send = async (data: string) => {
      pane.type(data);
      await vi.waitFor(() => expect(writes).toEqual([data]));
      writes.length = 0;
    };
    await show(initialPrompt);
    const finishAndRunPwd = async (tail: string) => {
      await show(tail + "\x1b]133;D;0\x07\r\n" + prompt);
      await send("pwd\r");
      await show("pwd\r\n\x1b]133;C\x07/work\x1b]133;D;0\x07\r\n" + prompt);
      await vi.waitFor(() => expect(entries).toHaveLength(2));
      expect(entries[1]).toMatchObject({ command: "pwd", output: "/work", exit: 0 });
    };
    return { pane, entries, show, send, exitBefore, finishAndRunPwd, host, settings, connections };
  }

  it.each(["local", "host", "telnet"] as const)(
    "keeps the last %s output without D or a newline at the History IPC boundary",
    async (kind) => {
      const { pane, entries, show, exitBefore, host } = await open(kind);
      pane.type("exec printf last\r");
      await show("exec printf last\r\n\x1b]133;C\x07");
      await exitBefore("last");
      expect(entries).toMatchObject([
        {
          host,
          command: "exec printf last",
          output: "last",
          exit: null,
          session: expect.stringMatching(/-1$/u),
        },
      ]);
    },
  );

  it.each([
    { name: "interrupt", input: "482601", interrupt: true, tail: "\r\n482601^C" },
    { name: "overwrite", input: "482601", interrupt: true, tail: "\r\x1b[2K482601" },
    { name: "Enter", input: "482601\r", tail: "\r\n482601" },
    { name: "repeated echo", input: "482601\r", tail: "482601\r\n482601^C" },
    { name: "pending", input: "482601", tail: "\r\n482601", output: "ready" },
    { name: "paste", input: "row1\r482601", tail: "row1\r\n482601" },
    { name: "interrupted paste", input: "row1\r482601", interrupt: true, tail: "row1\r\n482601^C" },
    {
      name: "alternate",
      input: "482601",
      alternate: true,
      tail: "\x1b[?1049l482601",
      output: "ready",
    },
    {
      name: "ordinary",
      input: "482601\r",
      tail: "482601\r\ndenied",
      output: "ready\nAPI key: •••\ndenied",
    },
  ])(
    "excludes the answer from History after $name",
    async ({ input, interrupt, alternate, tail, output }) => {
      const { pane, entries, show, exitBefore } = await open("local");
      pane.type("login\r");
      await show("login\r\n\x1b]133;C\x07ready\r\nAPI key: ");
      pane.type(input, { paste: true, pasteConfirmed: true });
      if (alternate) {
        await show("\x1b[?1049h");
        pane.type("x");
      }
      if (interrupt) pane.interrupt();
      await exitBefore(tail + "\x1b]133;D;130\x07");
      expect(entries).toMatchObject([
        { command: "login", output: output ?? "ready\nAPI key: •••", exit: 130 },
      ]);
    },
  );

  it.each(["local", "host", "telnet"] as const)(
    "protects earlier answers through a second question and held %s output",
    async (kind) => {
      const { entries, show, send, exitBefore } = await open(kind);
      await send("login\r");
      await show("login\r\n\x1b]133;C\x07ready\r\nAPI key: ");
      await send("482601\r");
      await show("482601\r\nContinue? ");
      await send("y\r");
      await exitBefore("y\r\ndenied\r\n482601^C");
      expect(entries).toMatchObject([
        { command: "login", output: "ready\nAPI key: •••\nContinue? •••\ndenied", exit: null },
      ]);
    },
  );

  it.each([
    { name: "intact copy", tail: "482601", result: "", exit: null },
    { name: "cursor left", tail: "482601\x1b[D", result: "", exit: null },
    { name: "cursor left at D", tail: "482601\x1b[D\x1b]133;D;1\x07", result: "", exit: 1 },
    { name: "ordinary text", tail: "denied!\x1b[D", result: "\ndenied", exit: null },
  ])(
    "checks the whole echo before clipping to the cursor ($name)",
    async ({ tail, result, exit }) => {
      const { entries, show, send, exitBefore } = await open("local");
      await send("login\r");
      await show("login\r\n\x1b]133;C\x07ready\r\nAPI key: ");
      await send("482601\r");
      await exitBefore("482601\r\n" + tail);
      expect(entries).toMatchObject([
        { command: "login", output: "ready\nAPI key: •••" + result, exit },
      ]);
    },
  );

  it("does not save the start of an answer wrapped across the row limit", async () => {
    const { pane, entries, show, send, exitBefore } = await open("local");
    await send("login\r");
    await show("login\r\n\x1b]133;C\x07ready\r\nAPI key: ");
    await send("482601\r");
    const filler = "ok\r\n".repeat(1997);
    await exitBefore("482601\r\n" + filler + ".".repeat(pane.terminal.cols - 3) + "482601");
    expect(entries).toMatchObject([
      { command: "login", output: "ready\nAPI key: •••" + "\nok".repeat(1997) },
    ]);
  });

  it("checks a redraw just beyond the last recorded row before it hides the echo", async () => {
    const { pane, entries, show, send, exitBefore } = await open("local");
    await send("login\r");
    await show("login\r\n\x1b]133;C\x07ready\r\nAPI key: ");
    await send("482601\r");
    await exitBefore(
      "482601\r\n" + "ok\r\n".repeat(1997) + ".".repeat(pane.terminal.cols - 3) + "482601\rOK",
    );
    expect(entries[0]).toMatchObject({ output: "ready\nAPI key: •••" + "\nok".repeat(1997) });
  });

  it.each([
    { input: "\r", question: "Press Enter to continue", output: "finished" },
    { input: "no\r", question: "Continue?", output: "nothing to do\nfinished" },
  ])("keeps the result after $question", async ({ input, question, output }) => {
    const { entries, show, send, exitBefore } = await open("local");
    await send("check\r");
    await show("check\r\n\x1b]133;C\x07" + question + " ");
    await send(input);
    await exitBefore(input + "\n" + output.replaceAll("\n", "\r\n"));
    expect(entries).toMatchObject([{ command: "check", output: question + " •••\n" + output }]);
  });

  it.each(
    (["local", "host", "telnet"] as const).flatMap((kind) =>
      ["$ ", "dev% "].flatMap((shell) =>
        [true, false].flatMap((marks) =>
          [false, true].map((trailing) => ({
            kind,
            shell,
            marks,
            trailing,
            quoted: JSON.stringify(shell),
          })),
        ),
      ),
    ),
  )(
    "keeps a held final percentage at a $quoted prompt ($kind, marks $marks, space $trailing)",
    async ({ kind, shell, marks, trailing }) => {
      const { entries, show, send, exitBefore } = await open(
        kind,
        marks ? "\x1b]133;A\x07" + shell + "\x1b]133;B\x07" : shell,
      );
      const space = trailing ? " " : "";
      // At `dev% `, a status can also start with the prompt's letters.
      const status = shell === "dev% " ? "device 100%" : "progress 100%";
      const command = `exec printf 'first\\n${status}%${space}'`;
      await send(command + "\r");
      await show(command + "\r\n" + (marks ? "\x1b]133;C\x07" : ""));
      await exitBefore("first\r\n" + status + space);
      expect(entries).toMatchObject([{ command, output: "first\n" + status, exit: null }]);
    },
  );

  it.each(["local", "host", "telnet"] as const)(
    "still leaves out a %s prompt redrawn after a cd without shell marks",
    async (kind) => {
      const { entries, show, send, exitBefore } = await open(kind, "user@box:~$ ");
      await send("check\r");
      await show("check\r\n");
      await exitBefore("first\r\nuser@box:/tmp$ ");
      expect(entries).toMatchObject([{ command: "check", output: "first", exit: null }]);
    },
  );

  it.each(
    (["local", "host", "telnet"] as const).flatMap((kind) =>
      [
        { wrapped: false, echo: false },
        { wrapped: true, echo: false },
        { wrapped: true, echo: true },
      ].map(({ wrapped, echo }) => ({ kind, wrapped, echo })),
    ),
  )(
    "keeps a hidden login's result at the next unmarked $kind prompt (wrap $wrapped, copy $echo)",
    async ({ kind, wrapped, echo }) => {
      const { pane, entries, show, send } = await open(kind, "$ ");
      const cols = pane.terminal.cols;
      // No spaces: a wrap never falls where trimming could change the line.
      const result = wrapped
        ? "uid=0(root)" + ",groups=0(root)".repeat(Math.ceil(cols / 15) + 1)
        : "uid=0(root)";
      await send("sudo id\r");
      await show("sudo id\r\n[sudo] password for alice: ");
      await send("482601\r");
      // A delayed copy of the answer spans the wrap and is left out.
      const copy = echo ? ".".repeat(cols - 3) + "482601\r\n" : "";
      await show("\r\n" + result + "\r\n" + copy + "$ ");
      await send("pwd\r");
      await vi.waitFor(() => expect(entries).toHaveLength(1));
      await show("pwd\r\n/work\r\n$ ");
      await send("true\r");
      await vi.waitFor(() => expect(entries).toHaveLength(2));
      expect(entries).toMatchObject([
        {
          command: "sudo id",
          output: "[sudo] password for alice: •••\n" + result,
          exit: null,
        },
        { command: "pwd", output: "/work", exit: null },
      ]);
    },
  );

  it.each(["local", "host", "telnet"] as const)(
    "keeps a wrapped final percentage whose last %s row matches the prompt",
    async (kind) => {
      const { pane, entries, show, send, exitBefore } = await open(
        kind,
        "\x1b]133;A\x07% \x1b]133;B\x07",
      );
      await send("progress\r");
      await show("progress\r\n\x1b]133;C\x07");
      const output = ".".repeat(pane.terminal.cols - 3) + "100%";
      await exitBefore(output);
      expect(entries).toMatchObject([{ command: "progress", output, exit: null }]);
    },
  );

  it.each(["exit", "next command"])(
    "keeps distinct results after a choice on %s",
    async (finish) => {
      const { entries, show, send, exitBefore, finishAndRunPwd } = await open("host");
      await send("update\r");
      await show("update\r\n\x1b]133;C\x07Choose: ");
      await send("1\r");
      const tail = "1\r\nupdated 12 files\r\nfinished\r\n1";
      await (finish === "exit" ? exitBefore : finishAndRunPwd)(tail);
      expect(entries[0]).toMatchObject({
        command: "update",
        output: "Choose: •••\nupdated 12 files\nfinished",
      });
    },
  );

  it.each(["exit", "next command"])("keeps a hidden login's result on %s", async (finish) => {
    const { entries, show, send, exitBefore, finishAndRunPwd } = await open("local");
    await send("sudo id\r");
    await show("sudo id\r\n\x1b]133;C\x07[sudo] password for alice: ");
    await send("482601\r");
    await (finish === "exit" ? exitBefore : finishAndRunPwd)("\r\nuid=0(root)");
    expect(entries[0]).toMatchObject({
      command: "sudo id",
      output: "[sudo] password for alice: •••\nuid=0(root)",
    });
  });

  it.each([
    { edit: "\x1b[D\x1b[K", another: false },
    { edit: "\b \b", another: true },
  ])("hides an erased copy (second question $another)", async ({ edit, another }) => {
    const { entries, show, send, exitBefore, finishAndRunPwd } = await open("telnet");
    await send("login\r");
    await show("login\r\n\x1b]133;C\x07API key: ");
    await send("482601\r");
    await show("482601\r\n" + (another ? "Continue? " : ""));
    if (another) await send("y\r");
    await (another ? finishAndRunPwd : exitBefore)(
      (another ? "y\r\n" : "") + "denied\r\n482601" + edit,
    );
    expect(entries[0]).toMatchObject({
      command: "login",
      output: "API key: •••\n" + (another ? "Continue? •••\n" : "") + "denied",
    });
  });

  it.each([
    { extra: 0, exit: false },
    { extra: 0, exit: true },
    { extra: 1, exit: true },
    { extra: 1, exit: false },
    { extra: 1200, exit: false },
  ])(
    "retains bounded output across scrollback eviction (extra $extra, exit $exit)",
    async ({ extra, exit }) => {
      const { pane, entries, show, send, exitBefore, finishAndRunPwd } = await open(
        "local",
        prompt,
        1000,
      );
      expect(pane.terminal.options.scrollback).toBe(1000);
      await send("check\r");
      await show("check\r\n\x1b]133;C\x07");
      const count = 1000 + pane.terminal.rows - 2 + extra;
      const lines = ["start", ...Array.from({ length: count }, (_, i) => String(i)), "last"];
      await (exit ? exitBefore : finishAndRunPwd)(lines.join("\r\n"));
      expect(entries[0]).toMatchObject({
        command: "check",
        output: lines.slice(0, 2000).join("\n"),
      });
    },
  );

  it.each([
    { kind: "local", extra: 0, finish: "exit" },
    { kind: "local", extra: 1, finish: "exit" },
    { kind: "host", extra: 1, finish: "D" },
    { kind: "telnet", extra: 1, finish: "pwd" },
    { kind: "local", extra: 1, finish: "filtered" },
  ] as const)(
    "keeps a final soft wrap across eviction ($kind, $extra extra cells, $finish)",
    async ({ kind, extra, finish }) => {
      const { pane, entries, show, send, exitBefore, finishAndRunPwd } = await open(
        kind,
        prompt,
        1000,
      );
      if (finish === "filtered") optimizeWebKitScrollback(pane.terminal);
      await send("check\r");
      await show("check\r\n\x1b]133;C\x07");
      const lines = Array.from({ length: 1000 + pane.terminal.rows - 2 }, (_, i) => String(i));
      const last = "x".repeat(pane.terminal.cols * 2 + extra);
      const tail = [...lines, last].join("\r\n");
      if (finish === "pwd") await finishAndRunPwd(tail);
      else await exitBefore(tail + (finish === "D" ? "\x1b]133;D;4\x07" : ""));
      const output = [...lines, last].join("\n");
      expect(entries[0]).toMatchObject({
        command: "check",
        output,
        exit: finish === "D" ? 4 : finish === "pwd" ? 0 : null,
      });
    },
  );

  it("keeps the bounded start of a single long wrapped line on exit", async () => {
    const { pane, entries, show, send, exitBefore } = await open("local", prompt, 1000);
    await send("check\r");
    await show("check\r\n\x1b]133;C\x07");
    const text = "start" + "x".repeat((1000 + pane.terminal.rows) * pane.terminal.cols);
    await exitBefore(text);
    expect(entries[0]).toMatchObject({ command: "check", output: text.slice(0, 68 * 1024) });
  });

  it.each(["disconnect", "dispose", "marked dispose"])(
    "excludes an unfinished wrapped line after a checkpoint on %s",
    async (finish) => {
      const { pane, entries, show, send, connections } = await open("telnet", prompt, 1000);
      await send("check\r");
      const tail = "x".repeat((1000 + pane.terminal.rows + 4) * pane.terminal.cols);
      await show("check\r\n\x1b]133;C\x07ready\r\n" + tail);
      if (finish === "marked dispose") await show("\x1b]133;D;0\x07");
      if (finish === "disconnect") connections[0]!.onExit(null, true);
      else pane.dispose();
      await vi.waitFor(() =>
        expect(entries).toMatchObject([{ command: "check", output: "ready" }]),
      );
    },
  );

  it.each([
    { login: false, finish: "exit" },
    { login: false, finish: "wrapped question" },
    { login: false, finish: "D" },
    { login: true, finish: "pwd" },
    { login: true, finish: "late copy" },
    { login: false, finish: "row limit" },
  ])(
    "keeps safe output when an answer scrolls away (login $login, $finish)",
    async ({ login, finish }) => {
      const { pane, entries, show, send, exitBefore, finishAndRunPwd } = await open(
        "host",
        prompt,
        1000,
      );
      const question = login
        ? "[sudo] password for alice: "
        : (finish === "wrapped question" ? ".".repeat(pane.terminal.cols - 2) : "") + "Continue? ";
      await send("check\r");
      await show("check\r\n\x1b]133;C\x07ready\r\n" + question);
      await send(login ? "482601\r" : "y\r");
      const count = finish === "row limit" ? 2500 : 1000 + pane.terminal.rows - 1;
      const tail = (login ? "" : "y") + "\r\n" + "ok\r\n".repeat(count) + "finished";
      if (finish === "pwd") await finishAndRunPwd(tail);
      else if (finish === "late copy") await exitBefore(tail + "\r\n482601\rOK\r\n");
      else await exitBefore(tail + (finish === "D" ? "\x1b]133;D;0\x07" : ""));
      const result = "ready\n" + question + "•••" + "\nok".repeat(Math.min(count, 1998));
      expect(entries[0]).toMatchObject({
        command: "check",
        output: result + (finish === "row limit" ? "" : "\nfinished"),
      });
    },
  );

  it.each([
    { kind: "local", name: "overwrite", copy: "482601\rOK\r\n", answer: "482601", next: true },
    { kind: "host", name: "split overwrite", copy: "\rOK\r\n", answer: "482601", split: true },
    { kind: "telnet", name: "leading deletion", copy: "tulips\r\x1b[P\x1b[5C", answer: "tulips" },
    {
      kind: "local",
      name: "interior deletion",
      copy: "tulips\x1b[3D\x1b[P\x1b[2C",
      answer: "tulips",
      next: true,
    },
    { kind: "host", name: "decorated erase", copy: "tulips\b \b ^C", answer: "tulips" },
    { kind: "telnet", name: "wrapped edit", copy: "tulips\b \b ^C", answer: "tulips", wrap: true },
    {
      kind: "host",
      name: "earlier answer",
      copy: "tulips\b \b ^C",
      answer: "tulips",
      another: true,
      next: true,
    },
    {
      kind: "local",
      name: "ordinary status",
      copy: "exit code 4\r\nfinished",
      answer: "482601",
      result: "\nexit code 4\nfinished",
    },
    {
      kind: "local",
      name: "literal output",
      copy: "OK2601\r\n",
      answer: "482601",
      result: "\nOK2601",
      next: true,
    },
    {
      kind: "host",
      name: "progress overwrite",
      copy: "working\rOK\x1b[K\r\nfinished",
      answer: "482601",
      result: "\nOK\nfinished",
    },
  ] as const)(
    "checks a delayed answer before terminal edits ($name)",
    async ({ kind, copy, answer, ...options }) => {
      const { pane, entries, show, send, exitBefore, finishAndRunPwd } = await open(kind);
      const question = "another" in options ? "API key: " : "[sudo] password for alice: ";
      await send("login\r");
      await show("login\r\n\x1b]133;C\x07" + question);
      await send(answer + "\r");
      if ("another" in options) {
        await show(answer + "\r\nContinue? ");
        await send("y\r");
      }
      const prefix = ("another" in options ? "y" : "") + "\r\nready\r\n";
      if ("split" in options) await show(prefix + answer);
      const tail =
        ("split" in options ? "" : prefix) +
        ("wrap" in options ? ".".repeat(pane.terminal.cols - 3) : "") +
        copy;
      await ("next" in options ? finishAndRunPwd : exitBefore)(tail);
      const output =
        question +
        "•••" +
        ("another" in options ? "\nContinue? •••" : "") +
        "\nready" +
        ("result" in options ? options.result : "");
      expect(entries[0]).toMatchObject({ command: "login", output });
    },
  );

  it.each([
    { edit: "erase", echo: false, next: false },
    { edit: "selective erase", echo: false, next: false },
    { edit: "wrap into the next row", echo: false, next: false },
    { edit: "wrap into the next row", echo: true, next: true },
    { edit: "delete wrapped row", echo: true, next: false },
    { edit: "delete wrapped row", echo: false, next: true },
  ])(
    "keeps the safe prefix across $edit (echo $echo, next command $next)",
    async ({ edit, echo, next }) => {
      const { pane, entries, show, send, exitBefore, finishAndRunPwd } = await open("host");
      await send("login\r");
      await show("login\r\n\x1b]133;C\x07[sudo] password for alice: ");
      await send("tulips\r");
      const cols = pane.terminal.cols;
      const prefix = (echo ? "tulips" : "") + "\r\nready\r\n";
      const copy = (edit === "delete wrapped row" ? ".".repeat(cols - 3) : "") + "tulips";
      // A single print can start in empty cells after "ready" and overwrite the next row.
      const change =
        edit === "wrap into the next row"
          ? "\x1b[A" + ".".repeat(cols - 6) + "OK\x1b[4C"
          : edit === "delete wrapped row"
            ? "\x1b[M"
            : "\x1b[5D\x1b[" + (edit === "erase" ? "" : "?") + "1K\x1b[5C";
      if (next) await show(prefix + copy);
      await (next ? finishAndRunPwd : exitBefore)((next ? "" : prefix + copy) + change);
      expect(entries[0]).toMatchObject({
        command: "login",
        output: "[sudo] password for alice: •••\nready",
        exit: next ? 0 : null,
      });
    },
  );

  it.each([
    { edit: "insert", keys: ["tulps", "\x1b[D", "\x1b[D", "i", "\r"] },
    { edit: "replace", keys: ["tulips", "\x15", "lilies\r"] },
    { edit: "backspace", keys: ["tulips", "\x7f", "\r"] },
    { edit: "completion", keys: ["tu", "\t", "\r"] },
  ])("stops at the question after a local $edit", async ({ edit, keys }) => {
    const { entries, show, send, exitBefore, finishAndRunPwd } = await open("telnet");
    await send("login\r");
    await show("login\r\n\x1b]133;C\x07ready\r\n[sudo] password for alice: ");
    // oxlint-disable-next-line no-await-in-loop -- verify each key reaches the session before the next edit.
    for (const key of keys) await send(key);
    await (edit === "replace" ? finishAndRunPwd : exitBefore)("\r\ntulips");
    expect(entries[0]).toMatchObject({
      command: "login",
      output: "ready\n[sudo] password for alice: •••",
    });
  });

  it.each([
    { reply: "1", status: "updated 1 file" },
    { reply: "1", status: "updated 1%" },
    { reply: "1", status: "updated 1.5%" },
    { reply: "1", status: "updated 1/10" },
    { reply: "1", status: "updated 0.1" },
    { reply: "10", status: "step 1/10" },
    { reply: "12", status: "updated 12,5%" },
    { reply: "no", status: "no changes" },
  ])("keeps a status containing a short reply ($status)", async ({ reply, status }) => {
    const { entries, show, send, finishAndRunPwd } = await open("local");
    await send("update\r");
    await show("update\r\n\x1b]133;C\x07Choose: ");
    await send(reply + "\r");
    await finishAndRunPwd(reply + "\r\n" + status + "\r\nfinished\r\nagain: " + reply);
    expect(entries[0]).toMatchObject({
      command: "update",
      output: "Choose: •••\n" + status + "\nfinished",
    });
  });

  it.each(
    (["local", "host", "telnet"] as const).flatMap((kind) =>
      ["%", ".5%", "/10"].flatMap((suffix) =>
        [
          { prior: "", choice: "1", printed: "1" },
          { prior: "loading...", choice: "1", printed: "1" },
          { prior: "loaded 21", choice: "1", printed: "" },
          { prior: "loaded 2.1", choice: "1", printed: "" },
          { prior: "loading 20", choice: "10", printed: "1" },
        ].flatMap((redraw) => [
          { kind, suffix, ...redraw, next: false },
          { kind, suffix, ...redraw, next: true },
        ]),
      ),
    ),
  )(
    "keeps split progress $choice$suffix and the last result ($kind, prior '$prior', next command $next)",
    async ({ kind, next, suffix, prior, choice, printed }) => {
      const { entries, show, send, exitBefore, finishAndRunPwd, host } = await open(kind);
      const session = await app.terminalTools.historySession(app.workspace.activeTab!.focused);
      expect(session).toMatch(/-1$/u);
      await send("update\r");
      await show("update\r\n\x1b]133;C\x07Choose: ");
      await send(choice + "\r");
      // #925: overwriting the 2 can leave a digit or a whole fraction past the cursor.
      await show(choice + "\r\n" + (prior ? prior + "\r" : "") + "updated " + printed);
      await (next ? finishAndRunPwd : exitBefore)(
        choice.slice(printed.length) + suffix + "\r\nfinished",
      );
      const update = {
        host,
        session,
        command: "update",
        output: "Choose: •••\nupdated " + choice + suffix + "\nfinished",
        exit: next ? 0 : null,
      };
      expect(entries).toMatchObject(next ? [update, { host, session }] : [update]);
    },
  );

  it.each([
    { prior: "loaded 22.1", write: "updated 1%", next: false },
    { prior: "loaded 22.1", write: "updated 1\x1b[0m%", next: true },
    { prior: "loaded 22.1", write: "updated 1%", next: false, full: true },
    { prior: "loaded 22.2", write: "updated 1%", next: false },
    { prior: "loaded 22.1", write: "updated 1%", next: false, append: " complete" },
    { prior: "loaded 22.1", write: "updated 1%", next: true, append: " complete", split: true },
  ])(
    "keeps a shorter redraw after erasing the old suffix (%j)",
    async ({ prior, write, next, full, append = "", split }) => {
      const initial = full ? "\r\n".repeat(1050) + prompt : prompt;
      const { pane, entries, show, send, exitBefore, finishAndRunPwd, host } = await open(
        "host",
        initial,
        1000,
      );
      const session = await app.terminalTools.historySession(app.workspace.activeTab!.focused);
      expect(session).toMatch(/-1$/u);
      await send("update\r");
      await show("update\r\n\x1b]133;C\x07Choose: ");
      await send("1\r");
      // #925: only the final digit beyond the cursor belongs to the previous status.
      await show("1\r\n" + prior + "\r" + write);
      const b = pane.terminal.buffer.active;
      const row = b.baseY + b.cursorY;
      expect(b.getLine(row)?.translateToString(true)).toBe("updated 1%" + prior.at(-1));
      if (split) await show("\x1b[K");
      await (next ? finishAndRunPwd : exitBefore)(
        (split ? "" : "\x1b[K") + append + "\r\nfinished",
      );
      const result = full ? row - 1 : row;
      expect(b.getLine(result)?.translateToString(true)).toBe("updated 1%" + append);
      expect(b.getLine(result + 1)?.translateToString(true)).toBe("finished");
      const update = {
        host,
        session,
        command: "update",
        output: "Choose: •••\nupdated 1%" + append + "\nfinished",
        exit: next ? 0 : null,
      };
      expect(entries).toMatchObject(next ? [update, { host, session }] : [update]);
    },
  );

  it.each([
    { neighbor: "s", append: " complete", next: false },
    { neighbor: " ", append: " complete", next: true },
    { neighbor: "s", append: "", next: false },
  ])(
    "keeps a redraw after erasing only the old choice (%j)",
    async ({ neighbor, append, next }) => {
      const { pane, entries, show, send, exitBefore, finishAndRunPwd, host } = await open("host");
      const session = await app.terminalTools.historySession(app.workspace.activeTab!.focused);
      expect(session).toMatch(/-1$/u);
      await send("update\r");
      await show("update\r\n\x1b]133;C\x07Choose: ");
      await send("1\r");
      // #925: ECH clears the old 1 but leaves the adjacent cell, even a printed space.
      await show("1\r\nready\r\nloaded 22.1" + neighbor + "\rupdated 1%");
      const b = pane.terminal.buffer.active;
      const row = b.baseY + b.cursorY;
      expect(b.cursorX).toBe(10);
      expect(b.getLine(row)?.translateToString(true)).toBe("updated 1%1" + neighbor);
      await (next ? finishAndRunPwd : exitBefore)("\x1b[X" + append + "\r\nfinished");
      const status = "updated 1%" + (append || " " + neighbor);
      expect(b.getLine(row)?.translateToString(true)).toBe(status);
      expect(b.getLine(row + 1)?.translateToString(true)).toBe("finished");
      const update = {
        host,
        session,
        command: "update",
        output: "Choose: •••\nready\n" + status + "\nfinished",
        exit: next ? 0 : null,
      };
      expect(entries).toMatchObject(next ? [update, { host, session }] : [update]);
    },
  );

  it("keeps a shorter redraw when the erase is the final operation", async () => {
    const { entries, show, send, exitBefore } = await open("telnet");
    await send("update\r");
    await show("update\r\n\x1b]133;C\x07Choose: ");
    await send("1\r");
    await show("1\r\nloaded 22.1\rupdated 1%");
    await exitBefore("\x1b[K");
    expect(entries).toMatchObject([
      { command: "update", output: "Choose: •••\nupdated 1%", exit: null },
    ]);
  });

  it.each([
    { choice: "1", prior: "loaded 22.1", write: "updated 1" },
    { choice: "10", prior: "loading 20", write: "updated 1" },
    { choice: "1", prior: "loaded 2221", write: "updated 2%", secret: true },
    { choice: "1", prior: "loaded 21", write: "updated ", more: "1%" },
    { choice: "1", prior: "loaded 22.1", write: "updated 1%", more: "1%" },
    { choice: "1", prior: "loaded 22.1", write: "updated 1%", more: "\rOK" },
    { choice: "1", prior: "loaded 22.1", write: "updated 1%", more: "\x1b[2K" },
  ])(
    "keeps the cut for an unresolved redraw after an erase (%j)",
    async ({ choice, prior, write, more = "", secret }) => {
      const { entries, show, send, exitBefore } = await open("local");
      const question = secret ? "[sudo] password for alice: " : "Choose: ";
      await send("update\r");
      await show("update\r\n\x1b]133;C\x07" + question);
      await send(choice + "\r");
      await show((secret ? "" : choice) + "\r\nready\r\n" + prior + "\r" + write);
      await exitBefore("\x1b[K" + more + "\r\nfinished");
      expect(entries).toMatchObject([
        { command: "update", output: question + "•••\nready", exit: null },
      ]);
    },
  );

  it.each([
    { rest: "0%", kept: "" },
    { rest: "2%", kept: "\nprogress 12%\nfinished" },
    { rest: "\rOK", kept: "" },
    { rest: "0%", kept: "", erase: "\x1b[2X", suffix: "s" },
    { rest: "2%", kept: "\nprogress 12%\nfinished", erase: "\x1b[X" },
    { rest: "", kept: "", erase: "\x1b[2X", suffix: "s" },
  ])(
    "checks a split replacement in the erased field (%j)",
    async ({ rest, kept, erase = "\x1b[K", suffix = "" }) => {
      const { entries, show, send, exitBefore } = await open("local");
      await send("update\r");
      await show("update\r\n\x1b]133;C\x07Choose: ");
      await send("10\r");
      // Both 10 and 12 start with the same digit in the cleared field.
      await show("10\r\nready\r\nloading 210" + suffix + "\rprogress " + erase + "1");
      await exitBefore(rest + "\r\nfinished");
      expect(entries).toMatchObject([
        { command: "update", output: "Choose: •••\nready" + kept, exit: null },
      ]);
    },
  );

  it.each([
    { rest: "2%", status: "progress 12%", keep: true },
    { rest: "0%", status: "progress 10%" },
    { rest: "", status: "progress 1 s" },
    { rest: "\rOK", status: "OKogress 1 s" },
    { rest: "\x1b[1K2%", status: " ".repeat(10) + "2%" },
    { rest: "2%", status: "progress 12%", secret: true },
    { rest: "2%", status: "progress 12%", pending: true },
    {
      choice: "100",
      prior: "loading 2100s",
      rest: "0\x1b[0m2%",
      status: "progress 102%",
      keep: true,
    },
    { choice: "100", prior: "loading 2100s", rest: "0\x1b[0m0%", status: "progress 100%" },
    {
      choice: "no",
      prior: "loading xno!",
      rest: "ext",
      status: "progress next",
      keep: true,
      next: true,
    },
  ])(
    "checks an erase between prints of a choice replacement (%j)",
    async ({
      choice = "10",
      prior = "loading 210s",
      rest,
      status,
      keep,
      next,
      secret,
      pending,
    }) => {
      const { pane, entries, show, send, exitBefore, finishAndRunPwd, host } = await open("host");
      const session = await app.terminalTools.historySession(app.workspace.activeTab!.focused);
      expect(session).toMatch(/-1$/u);
      const question = secret ? "[sudo] password for alice: " : "Choose: ";
      await send("update\r");
      await show("update\r\n\x1b]133;C\x07" + question);
      await send(choice + (pending ? "" : "\r"));
      // #925: the first character is new, but the rest of the apparent reply is old.
      await show((secret ? "" : choice) + "\r\nready\r\n" + prior + "\rprogress " + choice[0]);
      const b = pane.terminal.buffer.active;
      const row = b.baseY + b.cursorY;
      expect(b.cursorX).toBe(10);
      expect(b.getLine(row)?.translateToString(true)).toBe("progress " + choice + prior.at(-1));
      await (next ? finishAndRunPwd : exitBefore)("\x1b[X" + rest + "\r\nfinished");
      expect(b.getLine(row)?.translateToString(true)).toBe(status);
      expect(b.getLine(row + 1)?.translateToString(true)).toBe("finished");
      const update = {
        host,
        session,
        command: "update",
        output: pending ? "" : question + "•••\nready" + (keep ? "\n" + status + "\nfinished" : ""),
        exit: next ? 0 : null,
      };
      expect(entries).toMatchObject(next ? [update, { host, session }] : [update]);
    },
  );

  it("keeps a wide redraw while an old choice is still on the wrapped row", async () => {
    const { pane, entries, show, send, exitBefore } = await open("local");
    await send("update\r");
    await show("update\r\n\x1b]133;C\x07Choose: ");
    await send("1\r");
    // The 1 wraps. Erasing the 2 leaves it standing alone, well ahead of the next print.
    const pad = ".".repeat(pane.terminal.cols - 9);
    await show(
      "1\r\n" + pad + "loaded 2/1\x1b[A\r\x1b[" + (pad.length + 7) + "C\x1b[X\r" + pad + "更",
    );
    await exitBefore("新中: 1\x1b[0m%\r\nfinished");
    expect(entries).toMatchObject([
      { command: "update", output: "Choose: •••\n" + pad + "更新中: 1%\nfinished", exit: null },
    ]);
  });

  it.each([
    { rows: 700, width: 70, redraws: 200 },
    { rows: 700, width: 70, redraws: 200, erase: true },
    { rows: 1090, width: 70, redraws: 20 },
    { rows: 2050, width: 22, redraws: 20 },
  ])("bounds History reads on split redraws (%j)", async ({ rows, width, redraws, erase }) => {
    const { pane, entries, show, send, exitBefore, host } = await open("local", prompt, 3000);
    const session = await app.terminalTools.historySession(app.workspace.activeTab!.focused);
    pane.terminal.resize(72, 20);
    await send("update\r");
    await show("update\r\n\x1b]133;C\x07Choose: ");
    const choice = erase ? "10" : "1";
    const status = erase ? "now 12%" : "updated 1%";
    await send(choice + "\r");
    const line = "x".repeat(width);
    await show(choice + "\r\n" + (line + "\r\n").repeat(rows) + status);

    // #925: keep 200 redraws below 4 KiB so they share one parser batch.
    const redraw = erase ? "\rgo 210s\rnow 1\x1b[X2%" : "\rupdated 1\x1b[0m%";
    const getLine = vi.spyOn(pane.terminal.buffer.active, "getLine");
    let reads: number;
    try {
      await show(redraw.repeat(redraws));
      reads = getLine.mock.calls.length;
    } finally {
      getLine.mockRestore();
    }

    await exitBefore("\r\nfinished");
    expect(entries).toMatchObject([
      {
        host,
        session,
        command: "update",
        output: ("Choose: •••\n" + (line + "\n").repeat(rows) + status + "\nfinished")
          .split("\n")
          .slice(0, 2000)
          .join("\n")
          .slice(0, 68 * 1024)
          .trimEnd(),
        exit: null,
      },
    ]);
    // Allow one pass over scrollback plus the editable viewport and local match window.
    expect(reads).toBeLessThan(rows + (pane.terminal.rows + 16) * redraws);
  });

  it.each([
    { edit: "repaint", change: "after", kept: "\nafter" },
    { edit: "erase", change: "\x1b[2K", kept: "" },
  ])("uses the earlier row after a progress redraw ($edit)", async ({ change, kept }) => {
    const { entries, show, send, finishAndRunPwd, host } = await open("host");
    const session = await app.terminalTools.historySession(app.workspace.activeTab!.focused);
    await send("update\r");
    await show("update\r\n\x1b]133;C\x07Choose: ");
    await send("1\r");
    const earlier = "ready\r\n".repeat(50);
    await show("1\r\n" + earlier + "prior\r\nupdated 1%");
    // The second digit is standalone despite the old percent sign still on screen.
    await finishAndRunPwd("\rupdated 1\x1b[0m%\x1b[A\r" + change + "\x1b[B\rupdated 1");
    expect(entries).toMatchObject([
      {
        host,
        session,
        command: "update",
        output: "Choose: •••" + "\nready".repeat(50) + kept,
        exit: 0,
      },
      { host, session, command: "pwd", output: "/work", exit: 0 },
    ]);
  });

  it("checks earlier output again after a resize exposes scrollback for editing", async () => {
    const { pane, entries, show, send, exitBefore, host } = await open("local", prompt, 1000);
    const session = await app.terminalTools.historySession(app.workspace.activeTab!.focused);
    pane.terminal.resize(72, 20);
    await send("update\r");
    await show("update\r\n\x1b]133;C\x07Choose: ");
    await send("1\r");
    const lines = Array.from({ length: 48 }, (_, index) => "row " + String(index + 40));
    await show("1\r\n" + lines.join("\r\n") + "\r\nupdated 1%\rupdated 1\x1b[0m%");
    pane.terminal.resize(72, 65);
    await show("\x1b[25A\rrevised\x1b[25B\r");
    lines[lines.length - 25] = "revised";
    // Nothing extends the last digit, so History stops before this redraw.
    await exitBefore("updated 1");
    expect(entries).toMatchObject([
      { host, session, command: "update", exit: null, output: "Choose: •••\n" + lines.join("\n") },
    ]);
  });

  it("keeps earlier rows when the terminal deletes the unresolved choice line", async () => {
    const { entries, show, send, exitBefore } = await open("telnet");
    await send("update\r");
    await show("update\r\n\x1b]133;C\x07Choose: ");
    await send("1\r");
    await show("1\r\nready\r\nupdated 1%\rupdated 1");
    await exitBefore("\r\x1b[MOK");
    expect(entries).toMatchObject([
      { command: "update", output: "Choose: •••\nready", exit: null },
    ]);
  });

  it.each([
    { first: "1.", rest: "" },
    { first: "1/", rest: "\r\n10" },
    { first: "1.", rest: "done" },
    { first: "1/", rest: "\rOK" },
    { first: "1/10", rest: " again: 1" },
    { first: "..\ragain: 1", rest: "" },
    { first: ".%\ragain: 1", rest: "\r\nfinished" },
    { first: "..\ragain: 1", rest: "\rOK\x1b[K" },
    { first: "2.1\rupdated ", rest: "\rOK\x1b[K" },
    { first: "21.1\ragain: 1!", rest: "1%\rOK\x1b[K" },
  ])("cuts a repeated numeric reply (%j)", async ({ first, rest }) => {
    const { entries, show, send, finishAndRunPwd } = await open("host");
    await send("update\r");
    await show("update\r\n\x1b]133;C\x07Choose: ");
    await send("1\r");
    await show("1\r\nready\r\nagain: " + first);
    await finishAndRunPwd(rest);
    expect(entries[0]).toMatchObject({ command: "update", output: "Choose: •••\nready", exit: 0 });
  });

  it.each(["\x1b[A\n", "\x1b[?45h\r\b"])(
    "does not expose a reply when a control breaks its soft wrap (%j)",
    async (control) => {
      const { pane, entries, show, send, exitBefore } = await open("local");
      await send("login\r");
      await show("login\r\n\x1b]133;C\x07[sudo] password for alice: ");
      await send("tulips\r");
      await exitBefore("\r\nready\r\n" + ".".repeat(pane.terminal.cols - 3) + "tulips" + control);
      expect(entries[0]).toMatchObject({ output: "[sudo] password for alice: •••\nready" });
    },
  );

  it("keeps the stricter comparison after the same choice is used at a secret prompt", async () => {
    const { entries, show, send, exitBefore } = await open("host");
    await send("login\r");
    await show("login\r\n\x1b]133;C\x07Choose: ");
    await send("1\r");
    await show("1\r\nupdated 1 file\r\n[sudo] password for alice: ");
    await send("1\r");
    await exitBefore("\r\nready\r\n1 more");
    expect(entries[0]).toMatchObject({
      output: "Choose: •••\nupdated 1 file\n[sudo] password for alice: •••\nready",
    });
  });

  it("checks a private reply spanning the cursor before continuing a choice", async () => {
    const { entries, show, send, finishAndRunPwd } = await open("host");
    await send("login\r");
    await show("login\r\n\x1b]133;C\x07Choose: ");
    await send("1\r");
    await show("1\r\n[sudo] password for alice: ");
    await send("1234\r");
    // The stale cells complete a private reply until the next print overwrites it.
    await show("\r\nready\r\nloading..234\rupdated 1");
    await finishAndRunPwd("%\r\nfinished");
    expect(entries[0]).toMatchObject({
      output: "Choose: •••\n[sudo] password for alice: •••\nready",
    });
  });

  it("keeps an answer redrawn on a different line before Enter private", async () => {
    const { entries, show, send, exitBefore } = await open("local");
    await send("login\r");
    await show("login\r\n\x1b]133;C\x07ready\r\n[sudo] password for alice: ");
    await send("tulips");
    await show("\r\ntulips\rOK\x1b[4C");
    await send("\r");
    await exitBefore("\r\nfinished");
    expect(entries[0]).toMatchObject({ output: "ready\n[sudo] password for alice: •••" });
  });

  it.each([
    { kind: "local", wrap: false, split: false, next: false },
    { kind: "local", wrap: true, split: false, next: false },
    { kind: "host", wrap: true, split: false, next: true },
    { kind: "telnet", wrap: true, split: false, next: false },
    { kind: "local", wrap: true, split: true, next: false },
  ] as const)(
    "keeps a pending reply on a new line private ($kind, wrap $wrap, split $split)",
    async ({ kind, wrap, split, next }) => {
      const { pane, entries, show, send, exitBefore, finishAndRunPwd } = await open(kind);
      await send("login\r");
      await show("login\r\n\x1b]133;C\x07ready\r\n[sudo] password for alice: ");
      const reply = "tulips";
      await send(reply);
      const width = pane.terminal.cols;
      const redraw = ".".repeat(width - reply.length + Number(wrap)) + reply;
      if (split) await show("\r\n" + redraw.slice(0, width));
      await show((split ? redraw.slice(width) : "\r\n" + redraw) + "\rOK\x1b[4C");
      await send("\r");
      await (next ? finishAndRunPwd : exitBefore)("\r\nfinished");
      expect(entries[0]).toMatchObject({
        command: "login",
        output: "ready\n[sudo] password for alice: •••",
        exit: next ? 0 : null,
      });
    },
  );

  it.each([false, true])(
    "keeps a reply on the original wrapped question private (late echo %s)",
    async (late) => {
      const { pane, entries, show, send, finishAndRunPwd } = await open("host");
      const question = ".".repeat(2 * pane.terminal.cols - "API key: ".length - 3) + "API key: ";
      await send("login\r");
      await show("login\r\n\x1b]133;C\x07ready\r\n" + question);
      await send("tulips");
      await show("tul");
      if (!late) await show("ips");
      await send("\r");
      await finishAndRunPwd((late ? "ips" : "") + "\r\nfinished");
      expect(entries[0]).toMatchObject({ output: "ready\n" + question + "•••\nfinished" });
    },
  );

  it("does not treat an erased pending echo as a hidden login", async () => {
    const { entries, show, send, exitBefore } = await open("local");
    await send("login\r");
    await show("login\r\n\x1b]133;C\x07ready\r\n[sudo] password for alice: ");
    await send("tulips");
    await show("tulips\x1b[6D\x1b[K");
    await send("\r");
    await exitBefore("\r\nfinished");
    expect(entries[0]).toMatchObject({ output: "ready\n[sudo] password for alice: •••" });
  });

  it.each(["%", ".5%", "/10"])(
    "keeps the strict numeric comparison at a password prompt (1%s)",
    async (rest) => {
      const { entries, show, send, exitBefore } = await open("host");
      await send("login\r");
      await show("login\r\n\x1b]133;C\x07[sudo] password for alice: ");
      await send("1\r");
      await show("\r\nready\r\nupdated 1");
      await exitBefore(rest + "\r\nfinished");
      expect(entries[0]).toMatchObject({ output: "[sudo] password for alice: •••\nready" });
    },
  );

  it.each([
    { answer: "no", rest: "thing to do" },
    { answer: "no", rest: " changes" },
    { answer: "no", separator: " ", rest: "changes" },
    { answer: "1", rest: "2 files" },
    { answer: "1", rest: "%" },
    { answer: "1", separator: ".", rest: "5%" },
    { answer: "1", separator: "/", rest: "10" },
    { answer: "1", redraw: "...\r", separator: ".", rest: "5%" },
    { answer: "1", redraw: "...\r", separator: "/", rest: "10" },
  ])(
    "allows a short choice to grow across writes (%j)",
    async ({ answer, separator = "", rest, redraw = "" }) => {
      const { entries, show, send, exitBefore } = await open("local");
      await send("update\r");
      await show("update\r\n\x1b]133;C\x07Choose: ");
      await send(answer + "\r");
      await show(answer + "\r\n" + redraw + answer + separator);
      await exitBefore(rest + "\r\nfinished\r\n" + answer + "\rX");
      expect(entries[0]).toMatchObject({
        output: "Choose: •••\n" + answer + separator + rest + "\nfinished",
      });
    },
  );

  it("keeps a scrollback checkpoint private when capture is disabled", async () => {
    const { entries, show, send, settings, finishAndRunPwd } = await open("local", prompt, 1000);
    await send("before\r");
    await show("before\r\n\x1b]133;C\x07" + "old\r\n".repeat(1050));
    app.settings.take(await settings.set("history.enabled", false));
    await show("private\x1b]133;D;0\x07\r\n" + prompt);
    app.settings.take(await settings.set("history.enabled", true));
    await send("after\r");
    await show("after\r\n\x1b]133;C\x07");
    await finishAndRunPwd("visible");
    expect(entries[0]).toMatchObject({ command: "after", output: "visible" });
  });

  it.each([
    { change: "keep", edit: "\r\n", result: "ready\nAPI key: •••\ndenied" },
    { change: "delete answer", edit: "\r\x1b[M", result: "ready" },
    { change: "delete command", edit: "\r\x1b[2A\x1b[3M", result: "ready" },
  ])("never rereads disabled output after an edit ($change)", async ({ edit, result }) => {
    const { entries, show, send, exitBefore, settings } = await open("local");
    app.settings.take(await settings.set("history.enabled", false));
    await send("private\r");
    await show("private\r\n\x1b]133;C\x07private heading\x1b]133;D;0\x07\r\n" + prompt);
    app.settings.take(await settings.set("history.enabled", true));
    await send("login\r");
    await show("login\r\n\x1b]133;C\x07ready\r\nAPI key: ");
    await send("482601");
    await show("482601");
    await send("\r");
    await exitBefore(edit + "denied");
    expect(entries).toMatchObject([{ command: "login", output: result, exit: null }]);
  });

  it("keeps the complete question when it wraps before the answer", async () => {
    const { pane, entries, show, send, exitBefore } = await open("host");
    const question = ".".repeat(pane.terminal.cols - 3) + "API key: ";
    await send("login\r");
    await show("login\r\n\x1b]133;C\x07ready\r\n" + question);
    await send("482601\r");
    await exitBefore("482601\r\ndenied");
    expect(entries).toMatchObject([
      { command: "login", output: "ready\n" + question + "•••\ndenied" },
    ]);
  });

  it("keeps the first session's answer out of a retried Telnet session", async () => {
    const { pane, entries, show, connections } = await open("telnet");
    const old = connections[0]!;
    pane.type("login\r");
    await show("login\r\n\x1b]133;C\x07ready\r\nAPI key: ");
    pane.type("482601");
    pane.interrupt();
    old.onExit(null, true);
    await vi.waitFor(() => expect(pane.status.kind).toBe("failed"));
    pane.retry();
    await vi.waitFor(() => expect(pane.status.kind).toBe("running"));
    old.onOutput(encoder.encode("\r\n482601"));
    await show("\r\n" + prompt);
    pane.type("pwd\r");
    await show("pwd\r\n\x1b]133;C\x07/work\x1b]133;D;0\x07\r\n" + prompt);
    await vi.waitFor(() =>
      expect(entries).toMatchObject([
        {
          command: "login",
          session: expect.stringMatching(/-1$/u),
          output: "ready\nAPI key: •••",
          exit: null,
        },
        { command: "pwd", session: expect.stringMatching(/-2$/u), output: "/work", exit: 0 },
      ]),
    );
  });

  it("discards private input on opt-out and records only the next enabled command", async () => {
    const { pane, entries, show, exitBefore, settings } = await open("local");
    pane.type("login\r");
    await show("login\r\n\x1b]133;C\x07API key: ");
    pane.type("482601");
    app.settings.take(await settings.set("history.enabled", false));
    await show("482601\x1b]133;D;1\x07\r\n" + prompt);
    pane.type("private\r");
    await show("private\r\n\x1b]133;C\x07private result");
    app.settings.take(await settings.set("history.enabled", true));
    await show("\x1b]133;D;0\x07\r\n" + prompt);
    pane.type("pwd\r");
    await exitBefore("pwd\r\n\x1b]133;C\x07/work\x1b]133;D;0\x07");
    expect(entries).toMatchObject([{ command: "pwd", output: "/work", exit: 0 }]);
  });
});
