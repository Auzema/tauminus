// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/xterm";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { expect, it } from "vitest";
import { AppShell } from "@/app/shell.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { probe, runBenchmark, scenario, withAnimatedSpinner } from "./run.ts";
import { toHex } from "./stats.ts";
import "@/design/primitives.css";

it("publishes a fatal note and report when the full desktop shell is missing", async () => {
  const shell = new AppShell({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  try {
    expect(await shell.newLocalTerminal()).toEqual({ ok: true });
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

it.each([
  ["x", true],
  ["!", false],
] as const)("times only the echoed probe character (%s)", async (reply, matches) => {
  const host = document.createElement("div");
  document.body.append(host);
  const term = new Terminal({ cols: 40, rows: 8, allowProposedApi: true });
  try {
    term.open(host);
    await new Promise<void>((resolve) => term.write("ready> ", resolve));
    const pane: Pick<TerminalController, "terminal" | "benchmarkOutput"> = {
      terminal: term,
      benchmarkOutput: undefined,
    };
    term.onData((data) => {
      if (data === "x") {
        pane.benchmarkOutput?.();
        term.write(reply);
      }
    });
    const timing = await probe(pane);
    expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe("ready> " + reply);
    expect(timing.latencyMs < 1990).toBe(matches);
    expect(timing.rendered).toBe(matches);
    expect(timing.firstOutputAt).toBeGreaterThanOrEqual(timing.inputAt);
    expect(timing.echoParsedAt !== null).toBe(matches);
    const timestamps = [
      timing.inputAt,
      timing.firstOutputAt,
      timing.echoParsedAt,
      timing.finishedAt,
    ].filter((at) => at !== null);
    expect(timestamps).toEqual(timestamps.toSorted((a, b) => a - b));
    expect(pane.benchmarkOutput).toBeUndefined();
  } finally {
    term.dispose();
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
