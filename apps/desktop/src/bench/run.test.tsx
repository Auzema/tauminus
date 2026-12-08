// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/xterm";
import { TerminalController } from "@/features/terminal/controller.ts";
import { afterEach, expect, it } from "vitest";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import {
  finishBenchmark,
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

it("starts the next probe only after the current progress note and its shell prompt", async () => {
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
  await write(`X\r\nflood-done ${markers[1]}\r\n`);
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
});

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
