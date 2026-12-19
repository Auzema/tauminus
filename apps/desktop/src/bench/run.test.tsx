// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/xterm";
import { TerminalController } from "@/features/terminal/controller.ts";
import { afterEach, expect, it, vi } from "vitest";
import { Workbench } from "@/app/workbench.ts";
import { openSettingsStorage } from "@/app/settings-storage.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import {
  consumeCursorQueries,
  isWindowsHome,
  joinLocalPath,
  mixedAgentCommand,
  prepareMixedProfile,
  remotePayloadPath,
} from "./mixed.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import {
  finishBenchmark,
  mixedFlooding,
  note,
  probe,
  runBenchmark,
  scenario,
  withAnimatedSpinner,
} from "./run.ts";
import { toHex } from "./stats.ts";
import "@/design/primitives.css";

it("publishes a fatal note and report when the full desktop shell is missing", async () => {
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    expect(await shell.tabs.newLocalTerminal()).toEqual({ ok: true });
    const pane = shell.workspace.terminal(shell.workspace.activeTab!.focused)!;
    await new Promise<void>((done) => pane.terminal.write("ready> ", done));
    const commands: string[] = [];
    pane.terminal.onData((data) => commands.push(data));
    await runBenchmark(shell);
    const error =
      "Full shell unavailable: Hosts, expanded Agents and docked Inspector must be visible";
    const fatalNote = commands.at(-2);
    expect(fatalNote).toMatch(/^xtask flood note /);
    expect(fatalNote).toContain(toHex(`Benchmark stopped: ${error}`));
    expect(commands.at(-1)).toBe(`xtask flood report ${toHex(JSON.stringify({ error }))}\r`);
  } finally {
    shell.dispose();
  }
}, 15_000);

it("publishes all completed terminal scenarios and the reason an editor pane could not open", async () => {
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    expect(await shell.tabs.newLocalTerminal()).toEqual({ ok: true });
    const quiet = shell.workspace.terminal(shell.workspace.activeTab!.focused)!;
    const commands: string[] = [];
    quiet.terminal.onData((data) => commands.push(data));
    const scenarios = Array.from({ length: 7 }, (_, i) => ({
      name: `scenario ${i + 1}`,
      startedAt: 100 + i,
      endedAt: 101 + i,
      frames: 1,
      droppedShare: 0,
      maxGapMs: 16,
      latencyMs: { n: 1, p50: 1, p95: 1, p99: 1, max: 1 },
      completed: true,
    }));
    const terminal = {
      scenarios,
      firstOutputAt: 1,
      idleUntil: 2,
      textSeconds: 3,
      reducedMotionRequested: false,
    };
    await finishBenchmark(shell, quiet, quiet, terminal);
    expect(commands).toHaveLength(1);
    const hex = /^xtask flood report ([\da-f]+)\r$/u.exec(commands[0]!)![1]!;
    const json = new TextDecoder().decode(
      Uint8Array.from(hex.match(/../gu)!, (byte) => Number.parseInt(byte, 16)),
    );
    expect(JSON.parse(json)).toMatchObject({
      ...terminal,
      editor: { error: "The editor benchmark needs a visible terminal" },
      spinnerMode: "animated",
      finishedAt: expect.any(Number),
    });
  } finally {
    shell.dispose();
  }
});

type ProbePane = Pick<TerminalController, "terminal" | "benchmarkOutput">;
const probePanes: ProbePane[] = [];

async function readyPane(): Promise<ProbePane> {
  const host = document.createElement("div");
  document.body.append(host);
  const terminal = new Terminal({ cols: 40, rows: 8, allowProposedApi: true });
  const pane = { terminal, benchmarkOutput: undefined };
  probePanes.push(pane);
  terminal.open(host);
  await new Promise<void>((done) => terminal.write("ready> ", done));
  return pane;
}

afterEach(() => {
  for (const { terminal } of probePanes.splice(0)) {
    const host = terminal.element?.parentElement;
    terminal.dispose();
    host?.remove();
  }
});

function output(pane: ProbePane, text: string, messageIndex?: number) {
  const data = new TextEncoder().encode(text);
  const trace = pane.benchmarkOutput;
  trace?.received(data, messageIndex);
  pane.terminal.write(data, () => trace?.parsed(data));
}

it.each(["echo", "wrong", "silent", "overwritten"] as const)(
  "records only stages the probe reached (%s)",
  async (reply) => {
    const pane = await readyPane();
    pane.terminal.onData((key) => {
      if (key === "\u007f" || reply === "silent") return;
      if (reply === "overwritten") {
        // Parse the echo and overwrite separately, with both inside one paint.
        output(pane, "\x1b[?2026h" + key);
        output(pane, "\b!\x1b[?2026l");
      } else {
        output(pane, reply === "wrong" ? "!" : key);
      }
    });
    const timing = await probe(pane);
    const matched = reply === "echo" || reply === "overwritten";
    expect(timing.rendered).toBe(reply === "echo");
    expect(timing.firstOutputAt !== null).toBe(reply !== "silent");
    expect(timing.echoOutputAt !== null).toBe(matched);
    expect(timing.echoParsedAt !== null).toBe(matched);
    expect(timing.echoMessageIndex).toBeNull();
    const stages = [
      timing.inputAt,
      timing.firstOutputAt,
      timing.echoOutputAt,
      timing.echoParsedAt,
      timing.finishedAt,
    ].filter((at) => at !== null);
    expect(stages).toEqual(stages.toSorted((a, b) => a - b));
    expect(timing.latencyMs).toBeCloseTo(timing.finishedAt - timing.inputAt, 2);
    expect(timing.latencyMs).toBeGreaterThanOrEqual(timing.rendered ? 0 : 1990);
    expect("timeoutDebug" in timing).toBe(!timing.rendered);
    expect(pane.benchmarkOutput).toBeUndefined();
  },
);

it("attributes the echo to its IPC message even when an earlier message and a later one overlap", async () => {
  const pane = await readyPane();
  const timing = probe(pane);
  const trace = pane.benchmarkOutput!;
  output(pane, "\x07");
  await new Promise<void>((done) => setTimeout(done, 10));
  // The scheduler can split a single IPC message and parse it after another arrives.
  const bytes = new TextEncoder().encode("\x07X\x1b[D");
  const beforeEcho = performance.timeOrigin + performance.now();
  trace.received(bytes, 7);
  const afterEcho = performance.timeOrigin + performance.now();
  await new Promise<void>((done) => setTimeout(done, 10));
  // A later IPC message positions the cursor after the already-written key.
  const move = new TextEncoder().encode("\x1b[C");
  trace.received(move, 8);
  const bell = bytes.subarray(0, 1);
  const echo = bytes.subarray(1);
  pane.terminal.write(bell, () => trace.parsed(bell));
  await new Promise<void>((done) => {
    pane.terminal.write(echo, () => {
      trace.parsed(echo);
      done();
    });
  });
  const afterParse = performance.timeOrigin + performance.now();
  await new Promise<void>((done) => setTimeout(done, 10));
  pane.terminal.write(move, () => trace.parsed(move));
  const sample = await timing;
  expect(sample.rendered).toBe(true);
  expect(sample.echoMessageIndex).toBe(7);
  expect(sample.firstOutputAt).toBeLessThan(beforeEcho);
  expect(sample.echoOutputAt).toBeGreaterThanOrEqual(beforeEcho);
  expect(sample.echoOutputAt).toBeLessThanOrEqual(afterEcho);
  expect(sample.echoParsedAt).toBeGreaterThan(afterEcho);
  expect(sample.echoParsedAt).toBeLessThanOrEqual(afterParse);
});

it("ignores a title containing the key when that letter was already in the cell", async () => {
  const pane = await readyPane();
  await new Promise<void>((done) => pane.terminal.write("X\b", done));
  pane.terminal.onData((key) => {
    if (key !== "\u007f") output(pane, "\x1b]0;" + key + "\x07\x1b[C");
  });
  const sample = await probe(pane);
  expect(sample.firstOutputAt).not.toBeNull();
  expect(sample.echoOutputAt).toBeNull();
  expect(sample.echoParsedAt).toBeNull();
  expect(sample.rendered).toBe(false);
  expect(sample.timeoutDebug).toMatchObject({
    cols: 40,
    rows: 8,
    x: 7,
    y: 0,
    cell: "X",
    cursorX: 8,
    cursorY: 0,
    chunksHex: toHex(`\x1b]0;${sample.key}\x07\x1b[C`),
  });
  expect(sample.timeoutDebug?.tail).toContain("ready> X");
});

it("recognises the new echo when the preceding backspace arrives in the same output", async () => {
  const pane = await readyPane();
  let erase = "";
  let index = 0;
  pane.terminal.onData((input) => {
    if (input === "\u007f") erase = "\b \b";
    else output(pane, erase + input, index++);
  });
  expect((await probe(pane)).rendered).toBe(true);
  const next = await probe(pane);
  expect(next.rendered).toBe(true);
  expect(next.echoMessageIndex).toBe(1);
  expect(pane.terminal.buffer.active.getLine(0)?.translateToString(true)).toBe(
    "ready> " + next.key,
  );
});

it("completes cleanly when ConPTY wraps immediately from the right edge", async () => {
  const pane = await readyPane();
  const buffer = pane.terminal.buffer.active;
  const pad = "a".repeat(pane.terminal.cols - 1 - buffer.cursorX);
  await new Promise<void>((done) => pane.terminal.write(pad, done));
  expect(buffer.cursorX).toBe(pane.terminal.cols - 1);

  let pendingReposition = "";
  pane.terminal.onData((input) => {
    if (input === "\u007f") {
      pendingReposition = `\x1b[1;${pane.terminal.cols}H`;
      return;
    }
    output(pane, `${pendingReposition}${input}\r\n`);
    pendingReposition = "";
  });

  const first = await probe(pane);
  expect(first.rendered).toBe(true);
  expect(first.echoOutputAt).not.toBeNull();
  expect(first.timeoutDebug).toBeUndefined();
  expect(buffer.cursorX).toBe(0);
  expect(buffer.baseY + buffer.cursorY).toBe(1);

  const second = await probe(pane);
  expect(second.rendered).toBe(true);
  expect(second.echoOutputAt).not.toBeNull();
  expect(
    buffer
      .getLine(0)
      ?.getCell(pane.terminal.cols - 1)
      ?.getChars(),
  ).toBe(second.key);
  expect(buffer.cursorX).toBe(0);
  expect(buffer.baseY + buffer.cursorY).toBe(1);
});

it("completes cleanly when ConPTY repositions from deferred wrap back to the right edge", async () => {
  const pane = await readyPane();
  const buffer = pane.terminal.buffer.active;
  const pad = "a".repeat(pane.terminal.cols - 1 - buffer.cursorX) + " ";
  await new Promise<void>((done) => pane.terminal.write(pad, done));
  expect(buffer.cursorX).toBe(pane.terminal.cols);
  expect(buffer.baseY + buffer.cursorY).toBe(0);
  expect(
    buffer
      .getLine(0)
      ?.getCell(pane.terminal.cols - 1)
      ?.getChars(),
  ).toBe(" ");

  let keys = 0;
  pane.terminal.onData((input) => {
    if (input === "\u007f") {
      // ConPTY erases the last column by overwriting space, leaving deferred wrap.
      if (keys === 1) output(pane, `\x1b[1;${pane.terminal.cols}H `);
      return;
    }
    keys += 1;
    output(pane, `\x1b[1;${pane.terminal.cols}H${input}`);
  });

  const first = await probe(pane);
  expect(first.rendered).toBe(true);
  expect(first.echoOutputAt).not.toBeNull();
  expect(first.timeoutDebug).toBeUndefined();
  await new Promise<void>((done) => pane.terminal.write("", done));
  expect(
    buffer
      .getLine(0)
      ?.getCell(pane.terminal.cols - 1)
      ?.getChars(),
  ).toBe(" ");
  expect(buffer.cursorX).toBe(pane.terminal.cols);
  expect(buffer.baseY + buffer.cursorY).toBe(0);

  const second = await probe(pane);
  expect(second.rendered).toBe(true);
  expect(second.echoOutputAt).not.toBeNull();
  expect(second.timeoutDebug).toBeUndefined();
  expect(
    buffer
      .getLine(0)
      ?.getCell(pane.terminal.cols - 1)
      ?.getChars(),
  ).toBe(second.key);
  expect(buffer.cursorX).toBe(pane.terminal.cols);
  expect(buffer.baseY + buffer.cursorY).toBe(0);
});

it("ignores a title containing the key when the right-edge cell already held it at deferred wrap", async () => {
  const pane = await readyPane();
  const buffer = pane.terminal.buffer.active;
  const pad = "a".repeat(pane.terminal.cols - 1 - buffer.cursorX) + "X";
  await new Promise<void>((done) => pane.terminal.write(pad, done));
  expect(buffer.cursorX).toBe(pane.terminal.cols);
  expect(buffer.baseY + buffer.cursorY).toBe(0);

  pane.terminal.onData((key) => {
    if (key !== "\u007f") output(pane, `\x1b]0;${key}\x07`);
  });

  const sample = await probe(pane);
  expect(sample.firstOutputAt).not.toBeNull();
  expect(sample.echoOutputAt).toBeNull();
  expect(sample.echoParsedAt).toBeNull();
  expect(sample.rendered).toBe(false);
});

it("does not count a timed-out input's late echo as the next probe", async () => {
  const pane = await readyPane();
  const inputs: string[] = [];
  pane.terminal.onData((input) => {
    if (input === "\u007f") {
      if (inputs.length >= 2) output(pane, "\b \b");
      return;
    }
    inputs.push(input);
    if (inputs.length >= 2) output(pane, inputs.length === 2 ? inputs[0]! : input, inputs.length);
  });
  expect(await probe(pane)).toMatchObject({ ambiguous: false, rendered: false });
  const second = await probe(pane);
  expect(second.ambiguous).toBe(false);
  expect(second.rendered).toBe(false);
  expect(second.firstOutputAt).not.toBeNull();
  expect(second.echoOutputAt).toBeNull();
  expect(second.echoParsedAt).toBeNull();
  const repeated = await probe(pane);
  expect(repeated.key).toBe(second.key);
  expect(repeated.ambiguous).toBe(true);
  expect(repeated.rendered).toBe(false);
  expect(repeated.echoOutputAt).toBeNull();
  expect(repeated.echoMessageIndex).toBeNull();
  expect(await probe(pane)).toMatchObject({ ambiguous: false, rendered: true });
}, 10_000);

it.each([false, true])(
  "requires the current progress note and prompt (ConPTY padding: %s)",
  async (padded) => {
    const pane = await readyPane();
    const markers: string[] = [];
    const keys: string[] = [];
    pane.terminal.onData((input) => {
      const marker = / (note\d+)\r$/.exec(input)?.[1];
      if (marker) markers.push(marker);
      else if (input !== "\u007f") {
        keys.push(input);
        output(pane, input);
      }
    });
    note(pane, "earlier progress");
    note(pane, "current progress");
    expect(new Set(markers).size).toBe(2);
    const write = (s: string) => new Promise<void>((done) => pane.terminal.write(s, done));
    await write(`\r\nflood-done ${markers[0]}\r\nready> `);
    const timing = probe(pane);
    const marker = `flood-done ${markers[1]}`;
    await write(`\r\n${marker}0\r\n${marker} extra\r\nready> `);
    await new Promise<void>((done) => setTimeout(done, 150));
    expect(keys).toEqual([]);
    await write(`X\r\n${padded ? marker.padEnd(pane.terminal.cols) : marker}\r\n`);
    await new Promise<void>((done) => setTimeout(done, 150));
    expect(keys).toEqual([]);
    expect(pane.benchmarkOutput).toBeUndefined();
    const beforePrompt = performance.timeOrigin + performance.now();
    await write("ready> ");
    const sample = await timing;
    expect(keys).toEqual([sample.key]);
    expect(sample.rendered).toBe(true);
    expect(sample.inputAt).toBeGreaterThanOrEqual(beforePrompt);
    expect(sample.firstOutputAt).toBeGreaterThanOrEqual(sample.inputAt);
  },
);

it("measures the session client's echo through the controller in benchmark builds", async () => {
  const host = document.createElement("div");
  document.body.append(host);
  const pane = new TerminalController(fakeSessions, { renderer: "dom" });
  try {
    pane.attach(host);
    await expect
      .poll(() => pane.terminal.buffer.active.getLine(0)?.translateToString(true))
      .toContain("$");
    const sample = await probe(pane);
    const bench = import.meta.env.VITE_TAUMINUS_BENCH === "1";
    expect(sample.firstOutputAt !== null).toBe(bench);
    expect(sample.echoOutputAt !== null).toBe(bench);
    expect(sample.echoParsedAt !== null).toBe(bench);
    expect(sample.rendered).toBe(bench);
  } finally {
    pane.dispose();
    host.remove();
  }
});

const stall = () => {
  const until = performance.now() + 180;
  while (performance.now() < until) {
    /* block the frame as a synchronous render would */
  }
};

it("reads automatic updates as disabled when constructing the mixed shell's settings", async () => {
  const settings = fakeSettings();
  await expect(
    prepareMixedProfile({ localHome: async () => "/home/ordinary" }, settings),
  ).rejects.toThrow("private HOME");
  await prepareMixedProfile({ localHome: async () => "/tmp/tauminus-mixed-test/home" }, settings);
  const loaded = await openSettingsStorage(undefined, settings);
  expect(loaded?.getItem("tauminus.updates.auto")).toBe("0");
});

it("accepts the runner's Windows scratch home", async () => {
  const settings = fakeSettings();
  await prepareMixedProfile(
    { localHome: async () => "C:\\Temp Folder\\tauminus-mixed-win_1\\home" },
    settings,
  );
  const loaded = await openSettingsStorage(undefined, settings);
  expect(loaded?.getItem("tauminus.updates.auto")).toBe("0");
});

it.each([
  "C:\\Users\\ordinary",
  "tauminus-mixed-win\\home",
  "C:tauminus-mixed-win\\home",
  "C:\\Temp/Other\\tauminus-mixed-win\\home",
  "C:\\Temp\\tauminus-mixed-win/home",
])("rejects %s as a benchmark home", async (home) => {
  await expect(
    prepareMixedProfile({ localHome: async () => home }, fakeSettings()),
  ).rejects.toThrow("private HOME");
});

it("uses native separators and executable names in local fixture paths", () => {
  const windows = "D:\\Temp\\tauminus-mixed-win\\home\\";
  const posix = "/tmp/tauminus-mixed-test/home/";
  expect(isWindowsHome(windows)).toBe(true);
  expect(isWindowsHome(posix)).toBe(false);
  expect(isWindowsHome("D:/Temp")).toBe(false);
  expect(joinLocalPath(windows, "received", "payload.bin")).toBe(
    "D:\\Temp\\tauminus-mixed-win\\home\\received\\payload.bin",
  );
  expect(joinLocalPath(posix, "received", "payload.bin")).toBe(
    "/tmp/tauminus-mixed-test/home/received/payload.bin",
  );
  expect(mixedAgentCommand(windows)).toEqual({
    executable: "D:\\Temp\\tauminus-mixed-win\\home\\mixed-agent.exe",
    args: ["flood", "agent", "240"],
  });
  expect(mixedAgentCommand(posix)).toEqual({
    executable: "/tmp/tauminus-mixed-test/home/mixed-agent",
    args: ["flood", "agent", "240"],
  });
});

it.each([
  ["/", "/source/payload.bin"],
  ["/fixture/home///", "/fixture/home/source/payload.bin"],
  ["/fixture/home", "/fixture/home/source/payload.bin"],
])("joins the SFTP payload to remote home %s", (home, expected) => {
  expect(remotePayloadPath(home)).toBe(expected);
});

it("counts coalesced cursor queries even when followed by >16 trailing characters", () => {
  expect(consumeCursorQueries("", "\x1b[6n0123456789abcdefghij")).toEqual({
    queries: 1,
    tail: "hij",
  });
});

it("counts multiple cursor queries in a single chunk", () => {
  expect(consumeCursorQueries("", "pre\x1b[6nmid\x1b[6npost\x1b[6")).toEqual({
    queries: 2,
    tail: "\x1b[6",
  });
});

it("counts cursor queries split across chunks without double-counting", () => {
  const twoPart1 = consumeCursorQueries("", "abc\x1b[");
  expect(twoPart1).toEqual({ queries: 0, tail: "c\x1b[" });
  const twoPart2 = consumeCursorQueries(twoPart1.tail, "6n trailing");
  expect(twoPart2).toEqual({ queries: 1, tail: "ing" });
  expect(consumeCursorQueries(twoPart2.tail, " more text")).toEqual({
    queries: 0,
    tail: "ext",
  });

  const threePart1 = consumeCursorQueries("", "\x1b");
  expect(threePart1).toEqual({ queries: 0, tail: "\x1b" });
  const threePart2 = consumeCursorQueries(threePart1.tail, "[6");
  expect(threePart2).toEqual({ queries: 0, tail: "\x1b[6" });
  const threePart3 = consumeCursorQueries(threePart2.tail, "n-done");
  expect(threePart3).toEqual({ queries: 1, tail: "one" });
  expect(consumeCursorQueries(threePart3.tail, " after")).toEqual({
    queries: 0,
    tail: "ter",
  });
});

it("excludes a finished flood pane even while its old y lines remain on screen", async () => {
  const panes = await Promise.all([readyPane(), readyPane(), readyPane()]);
  await Promise.all(
    panes.map((p) => new Promise<void>((done) => p.terminal.write("\r\ny\r\ny\r\n", done))),
  );
  expect(mixedFlooding(panes)).toBe(true);
  const host = panes[1].terminal.element!.parentElement!;
  const parent = host.parentElement!;
  host.style.opacity = "0";
  expect(mixedFlooding(panes)).toBe(false);
  host.style.opacity = "";
  expect(mixedFlooding(panes)).toBe(true);
  host.remove();
  expect(mixedFlooding(panes)).toBe(false);
  parent.append(host);
  expect(mixedFlooding(panes)).toBe(true);
  await new Promise<void>((done) => panes[0].terminal.write("flood-done mixed 60.000\r\n$ ", done));
  expect(mixedFlooding(panes)).toBe(false);
});

it("records when the quiet pane receives each input throughout a mixed scenario", async () => {
  const pane = await readyPane();
  const at: number[] = [];
  pane.terminal.onData((key) => {
    if (key === "X" || key === "Y") {
      at.push(performance.timeOrigin + performance.now());
      output(pane, key);
    } else if (key === "\u007f") {
      output(pane, "\b \b");
    }
  });
  const flood = { outputSeen: 123, rendererKind: "dom" as const };
  const result = await scenario(
    "probe coverage",
    pane,
    undefined,
    () => {
      flood.outputSeen += 456;
    },
    () => at.length === 3,
    8000,
    true,
    [flood],
  );
  expect(result.floodPanes).toEqual([
    { parsedBytes: 456, rendererStart: "dom", rendererEnd: "dom" },
  ]);
  const coverage = result.coverage!;
  expect(result.completed).toBe(true);
  expect(coverage.observedInputs).toBe(3);
  expect(result.latencyMs.n).toBe(3);
  expect(coverage.firstInputAt).toBeGreaterThanOrEqual(result.startedAt);
  expect(coverage.firstInputAt!).toBeLessThanOrEqual(at[0]!);
  expect(coverage.lastInputAt!).toBeLessThanOrEqual(at[2]!);
  expect(coverage.lastInputAt! - coverage.firstInputAt!).toBeGreaterThanOrEqual(500);
  expect(coverage.maxInputGapMs).toBeGreaterThanOrEqual(250);
  expect(result.droppedShare).toBe(
    coverage.droppedFrames / (result.frames + coverage.droppedFrames),
  );
});

it.each(["pause", "outstanding probe"])(
  "ends at the last parsed flood marker during a %s",
  async (when) => {
    const [quiet, ...floods] = await Promise.all([
      readyPane(),
      readyPane(),
      readyPane(),
      readyPane(),
    ]);
    let inputs = 0;
    let markerAt = 0;
    let sent = false;
    async function writeMarkers(key: string) {
      if (sent) return;
      sent = true;
      await Promise.all(
        floods.map(
          (pane) =>
            new Promise<void>((resolve) => {
              const parsed = pane.terminal.onWriteParsed(() => {
                parsed.dispose();
                markerAt = performance.timeOrigin + performance.now();
                resolve();
              });
              pane.terminal.write("\r\nflood-done mixed 60.000\r\n");
            }),
        ),
      );
      if (when === "outstanding probe") window.setTimeout(() => output(quiet, key), 120);
    }
    quiet.terminal.onData((key) => {
      if (key === "X" || key === "Y") {
        inputs++;
        if (when === "pause") output(quiet, key);
        else void writeMarkers(key);
      } else if (key === "\u007f" && when === "pause") {
        window.setTimeout(() => void writeMarkers(""), 20);
      }
    });
    const measured = await scenario(
      "parsed markers",
      quiet,
      undefined,
      () => {},
      floods,
      3000,
      true,
    );
    expect(measured.completed).toBe(true);
    expect(inputs).toBe(1);
    expect(measured.latencyMs.n).toBe(1);
    expect(Math.abs(measured.endedAt - markerAt)).toBeLessThan(15);
    expect(measured.latencyMs.p99).toBeGreaterThanOrEqual(when === "outstanding probe" ? 100 : 0);
  },
);

it.each([
  { boundary: "predates", completionAt: 2066, expectedFrames: 2 },
  { boundary: "equals", completionAt: 66, expectedFrames: 1 },
])(
  "ends an ordinary flood after $expectedFrames callbacks when the pending frame $boundary completion",
  async ({ completionAt, expectedFrames }) => {
    const nativeFrame = window.requestAnimationFrame.bind(window);
    let displayAt = 0;
    let finished = false;
    let framesAfterCompletion = 0;
    // The pending frame is stamped 66 ms. Its delivery clock advances 16 ms per callback.
    const clock = vi
      .spyOn(performance, "now")
      .mockImplementation(() => completionAt + 16 * framesAfterCompletion);
    const frames = vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) =>
      nativeFrame(() => {
        displayAt += 33;
        if (finished) framesAfterCompletion += 1;
        callback(displayAt);
      }),
    );
    try {
      const measured = await scenario(
        "ordinary flood",
        undefined,
        undefined,
        () => {},
        () => {
          finished = true;
          return true;
        },
        3000,
      );
      expect(measured.completed).toBe(true);
      expect(framesAfterCompletion).toBe(expectedFrames);
      expect(measured.startedAt).toBe(performance.timeOrigin + completionAt);
      expect(measured.endedAt - measured.startedAt).toBe(expectedFrames * 16);
      expect(measured.frames).toBe(expectedFrames);
      expect(measured.droppedShare).toBe(0.5);
    } finally {
      frames.mockRestore();
      clock.mockRestore();
    }
  },
);

it("bounds the mixed frame window by delivered callbacks when the display clock lags", async () => {
  const nativeFrame = window.requestAnimationFrame.bind(window);
  const frames = vi
    .spyOn(window, "requestAnimationFrame")
    .mockImplementation((callback) => nativeFrame((at) => callback(at - 2000)));
  try {
    const before = performance.timeOrigin + performance.now();
    let observations = 0;
    const measured = await scenario(
      "lagging display clock",
      undefined,
      undefined,
      () => {},
      () => ++observations === 2,
      3000,
      true,
    );
    expect(measured.completed).toBe(true);
    expect(measured.startedAt).toBeGreaterThanOrEqual(before);
    expect(measured.endedAt - measured.startedAt).toBeGreaterThanOrEqual(250);
    expect(measured.endedAt - measured.startedAt).toBeLessThan(1500);
  } finally {
    frames.mockRestore();
  }
});

it("stops counting mixed frames at flood completion when the next callback arrives late", async () => {
  const nativeFrame = window.requestAnimationFrame.bind(window);
  let pending: FrameRequestCallback | undefined;
  const frame = vi
    .spyOn(window, "requestAnimationFrame")
    .mockImplementationOnce(nativeFrame)
    .mockImplementation((callback) => {
      pending = callback;
      return 1;
    });
  let observations = 0;
  try {
    const measured = await scenario(
      "late post-flood frame",
      undefined,
      undefined,
      () => {},
      () => {
        if (++observations < 2) return false;
        // Release the withheld callback after the workload, if it is still needed.
        window.setTimeout(() => pending?.(performance.now()), 100);
        return true;
      },
      2000,
      true,
    );
    expect(measured.completed).toBe(true);
    expect(measured.frames).toBe(0);
    expect(measured.coverage!.droppedFrames).toBeGreaterThanOrEqual(10);
    expect(measured.maxGapMs).toBeCloseTo(measured.endedAt - measured.startedAt, 0);
  } finally {
    pending = undefined;
    frame.mockRestore();
  }
});

it.each(["start", "probe"])("releases the frame observer when %s fails", async (failure) => {
  vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
  const quiet = {
    benchmarkOutput: undefined,
    get terminal(): Terminal {
      throw new Error("probe failed");
    },
  };
  try {
    const result = scenario(
      "failed workload",
      failure === "probe" ? quiet : undefined,
      undefined,
      () => {
        if (failure === "start") throw new Error("start failed");
      },
      () => false,
      2000,
      true,
    );
    await Promise.resolve();
    vi.advanceTimersToNextFrame();
    await expect(result).rejects.toThrow(failure + " failed");
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    vi.useRealTimers();
  }
});

it.each(["start", "end"])(
  "counts a stalled frame at the %s of a measured scenario",
  async (boundary) => {
    let polls = 0;
    let completedAt = 0;
    const result = await scenario(
      "frame boundary fixture",
      undefined,
      undefined,
      () => {
        if (boundary === "start") stall();
      },
      () => {
        polls += 1;
        if (polls < 4) return false;
        if (boundary === "end") stall();
        completedAt = performance.timeOrigin + performance.now();
        return true;
      },
      2000,
    );
    expect(result.completed).toBe(true);
    expect(result.endedAt).toBeGreaterThanOrEqual(completedAt);
    expect(result.maxGapMs).toBeGreaterThan(140);
    expect(result.droppedShare).toBeGreaterThan(0.05);
  },
);

it("measures a turning Inspector arc while normal reduced-motion indicators stay static", async () => {
  document.documentElement.setAttribute("data-motion", "reduced");
  const inspector = document.createElement("section");
  document.body.append(inspector);
  inspector.innerHTML =
    '<span class="tm-spinner"><svg class="tm-spinner-arc"></svg><svg class="tm-spinner-mark"></svg></span>';
  try {
    await withAnimatedSpinner(inspector, async () => {
      const normal = inspector.querySelector(":scope > .tm-spinner .tm-spinner-arc")!;
      expect(getComputedStyle(normal).display).toBe("none");
      const mark = inspector.querySelector(".tm-bench-spinner .tm-spinner-mark")!;
      expect(getComputedStyle(mark).display).toBe("none");
      const arc = inspector.querySelector(".tm-bench-spinner .tm-spinner-arc")!;
      expect(arc.getBoundingClientRect().width).toBeGreaterThan(0);
      const initial = getComputedStyle(arc).transform;
      await new Promise((resolve) => setTimeout(resolve, 80));
      expect(getComputedStyle(arc).transform).not.toBe(initial);
    });
    expect(inspector.querySelector(".tm-bench-spinner")).toBeNull();
  } finally {
    inspector.remove();
    document.documentElement.removeAttribute("data-motion");
  }
});

it("reports the paused arc and removes it before any flood can start", async () => {
  const inspector = document.createElement("section");
  const style = document.createElement("style");
  style.textContent =
    ".tm-bench-spinner .tm-spinner-arc { animation-play-state: paused !important }";
  document.body.append(inspector, style);
  try {
    let started = false;
    await expect(
      withAnimatedSpinner(inspector, async () => {
        started = true;
      }),
    ).rejects.toThrow(/"playState":"paused","size":\[.*"systemReducedMotion":/);
    expect(started).toBe(false);
    expect(inspector.childElementCount).toBe(0);
  } finally {
    inspector.remove();
    style.remove();
  }
});
