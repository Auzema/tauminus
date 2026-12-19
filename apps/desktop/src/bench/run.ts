// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * The v0.1 benchmark, run by the app itself on every CI platform.
 *
 * Built in only when `VITE_TAUMINUS_BENCH` is "1"; `main.tsx` imports this
 * module behind that flag, so a normal build contains none of it. It splits
 * the first tab into four panes and runs `cargo xtask flood` in them, the
 * same output on every OS:
 *
 * 0. 10 s with the UI hidden, then 10 s with nothing to parse: the
 *    display's own frame pace, and the app's cost on top of it;
 * 1. `flood text 500` in one pane with and without the design-system spinner;
 * 2. `flood yes 60` in three panes at once, three rounds 30 s apart, so the
 *    memory samples show whether the webview keeps growing run after run.
 *
 * Meanwhile it counts animation frames and, every 250 ms, types one key into
 * the quiet fourth pane with `terminal.input` and times it until the echo is
 * on screen: the shell round trip, the output path and the paint, without
 * the OS keyboard path. The results go out through `flood report`, which
 * writes them where `TAUMINUS_BENCH_OUT` says. Memory is sampled from
 * outside, by the CI script, against the time stamps in the report.
 */

import { createElement } from "react";
import { createRoot } from "react-dom/client";
import { Spinner } from "@/design/Button.tsx";
import type { Workbench } from "@/app/workbench.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import { calibrateBenchmarkEcho } from "@/ipc/sessions.ts";

import { FrameCounter, type Summary, summarizeProbes, toHex } from "./stats.ts";
import "./spinner.css";

type FloodPane = Pick<TerminalController, "outputSeen" | "rendererKind">;

interface ScenarioResult {
  floodPanes?: {
    parsedBytes: number;
    rendererStart: FloodPane["rendererKind"];
    rendererEnd: FloodPane["rendererKind"];
  }[];
  name: string;
  startedAt: number;
  endedAt: number;
  frames: number;
  droppedShare: number;
  maxGapMs: number;
  latencyMs: Summary;
  completed: boolean;
  coverage?: {
    droppedFrames: number;
    emptyRefreshSlots: number;
    frameTailMs: number;
    observedInputs: number;
    firstInputAt: number | null;
    lastInputAt: number | null;
    maxInputGapMs: number;
  };
}

interface ProbeTimeoutDebug {
  cols: number;
  rows: number;
  x: number;
  y: number;
  cursorX: number;
  cursorY: number;
  cell: string | null;
  chunksHex: string;
  tail: string;
}

interface ProbeTiming {
  key: string;
  ambiguous: boolean;
  inputAt: number;
  firstOutputAt: number | null;
  echoOutputAt: number | null;
  echoMessageIndex: number | null;
  echoParsedAt: number | null;
  finishedAt: number;
  rendered: boolean;
  latencyMs: number;
  timeoutDebug?: ProbeTimeoutDebug;
}

const epoch = () => performance.timeOrigin + performance.now();
const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/** The last `rows` lines of a pane, newest last. */
function tail(controller: Pick<TerminalController, "terminal">, rows = 6): string {
  const buffer = controller.terminal.buffer.active;
  const end = buffer.baseY + buffer.cursorY;
  const lines: string[] = [];
  for (let y = Math.max(0, end - rows); y <= end; y += 1) {
    lines.push(buffer.getLine(y)?.translateToString(true) ?? "");
  }
  return lines.join("\n");
}

function isVisible(element: Element | null): boolean {
  if (!element) return false;
  const rect = element.getBoundingClientRect();
  return rect.width > 0 && rect.height > 0 && getComputedStyle(element).visibility === "visible";
}

async function waitFor(check: () => boolean, timeoutMs: number): Promise<boolean> {
  const until = performance.now() + timeoutMs;
  while (performance.now() < until) {
    if (check()) return true;
    // oxlint-disable-next-line no-await-in-loop -- polls until the condition holds
    await sleep(100);
  }
  return check();
}

// An echo from the local PTY retires earlier inputs in order.
const previousProbes = new WeakMap<
  TerminalController["terminal"],
  { key: string; unconfirmed: number; x: number; y: number }
>();
const pendingNotes = new WeakMap<TerminalController["terminal"], string>();
let noteNumber = 0;

/**
 * Types one key and times it until the echo is parsed and painted, then
 * erases it with a backspace, which every shell takes; cmd.exe has no
 * Ctrl+U to clear a line.
 */
export async function probe(
  pane: Pick<TerminalController, "terminal" | "benchmarkOutput">,
): Promise<ProbeTiming> {
  const { terminal } = pane;
  const marker = pendingNotes.get(terminal);
  if (marker) {
    // The marked note finishes before the shell prints its next prompt.
    const expected = `flood-done ${marker}`;
    const ready = await waitFor(() => {
      const lines = tail(pane, terminal.rows).split("\n");
      // ConPTY can repaint a completed line with explicit spaces to the right edge.
      return (
        !!lines.at(-1)?.trim() &&
        lines.slice(0, -1).some((line) => line === expected.padEnd(line.length))
      );
    }, 30_000);
    if (!ready) throw new Error(`Quiet shell did not return to its prompt after ${marker}`);
    pendingNotes.delete(terminal);
    previousProbes.delete(terminal);
  }
  if (pane.benchmarkOutput) throw new Error("A probe is already active on this pane");
  const previous = previousProbes.get(terminal);
  const ambiguous = previous?.unconfirmed === 2;
  const alternate = previous?.key === "X" ? "Y" : "X";
  const key = ambiguous ? previous.key : alternate;
  const byte = key.charCodeAt(0);
  const buffer = terminal.buffer.active;
  const cursorRow = buffer.baseY + buffer.cursorY;
  // The last erase can arrive in the same IPC message as this echo.
  // Windows ConPTY wraps immediately after writing the last column, leaving
  // the cursor at column 0 of the next row instead of deferred-wrapping at cols.
  const erasing =
    previous !== undefined &&
    ((previous.y === cursorRow && buffer.cursorX === previous.x + 1) ||
      (previous.x === terminal.cols - 1 && cursorRow === previous.y + 1 && buffer.cursorX === 0)) &&
    buffer.getLine(previous.y)?.getCell(previous.x)?.getChars() === previous.key;
  const column = erasing ? previous.x : buffer.cursorX;
  const row = erasing ? previous.y : cursorRow;
  const wrap = column >= terminal.cols;
  const x = wrap ? 0 : column;
  const y = row + Number(wrap);
  const current = { key, unconfirmed: Math.min(2, (previous?.unconfirmed ?? 0) + 1), x, y };
  previousProbes.set(terminal, current);
  interface EchoTarget {
    x: number;
    y: number;
    hadKey: boolean;
    cellEcho: { outputAt: number; messageIndex: number | null; parsedAt: number } | undefined;
  }
  const matchesCell = ({ x: tx, y: ty }: Pick<EchoTarget, "x" | "y">) =>
    terminal.buffer.active === buffer && buffer.getLine(ty)?.getCell(tx)?.getChars() === key;
  const matchesCursor = ({ x: tx, y: ty }: Pick<EchoTarget, "x" | "y">) => {
    const activeRow = buffer.baseY + buffer.cursorY;
    if (activeRow === ty && buffer.cursorX === tx + 1) return true;
    return tx === terminal.cols - 1 && activeRow === ty + 1 && buffer.cursorX === 0;
  };
  const createTarget = (tx: number, ty: number): EchoTarget => ({
    x: tx,
    y: ty,
    hadKey: matchesCell({ x: tx, y: ty }),
    cellEcho: undefined,
  });
  const targets = [createTarget(x, y)];
  if (wrap) {
    // From deferred wrap, Windows ConPTY may reposition to the right edge
    // instead of wrapping to the next line.
    targets.push(createTarget(terminal.cols - 1, row));
  }
  return new Promise((resolve) => {
    // Each native IPC message has its own ArrayBuffer. The scheduler may
    // split it into subarrays, preserving that buffer through the write callback.
    const arrivals = new WeakMap<
      ArrayBufferLike,
      { outputAt: number; messageIndex: number | null }
    >();
    const receivedBytes: number[] = [];
    let firstOutputAt: number | null = null;
    let matchedEcho: EchoTarget["cellEcho"];
    let matchedTarget: EchoTarget | undefined;
    pane.benchmarkOutput = {
      received(data, messageIndex) {
        const outputAt = epoch();
        firstOutputAt ??= outputAt;
        if (receivedBytes.length < 256) {
          const limit = Math.min(data.length, 256 - receivedBytes.length);
          for (let i = 0; i < limit; i += 1) receivedBytes.push(data[i]!);
        }
        arrivals.set(data.buffer, { outputAt, messageIndex: messageIndex ?? null });
      },
      parsed(chunk) {
        for (const target of targets) {
          const hasKey = matchesCell(target);
          if (!hasKey) target.cellEcho = undefined;
          else if (!target.hadKey && chunk.includes(byte)) {
            const arrival = arrivals.get(chunk.buffer);
            if (arrival) target.cellEcho = { ...arrival, parsedAt: epoch() };
          }
          target.hadKey = hasKey;
          if (target.cellEcho && matchesCursor(target)) {
            // If both keys are outstanding, a repeat can establish that the
            // other key has drained, but cannot time this particular input.
            current.unconfirmed = ambiguous ? 1 : 0;
            current.x = target.x;
            current.y = target.y;
            if (!ambiguous) {
              matchedEcho = target.cellEcho;
              matchedTarget = target;
            }
          }
        }
      },
    };
    const finish = (painted: boolean) => {
      const finished = performance.now();
      pane.benchmarkOutput = undefined;
      rendered.dispose();
      clearTimeout(timer);
      const timeoutDebug: ProbeTimeoutDebug | undefined = painted
        ? undefined
        : {
            cols: terminal.cols,
            rows: terminal.rows,
            x: current.x,
            y: current.y,
            cursorX: buffer.cursorX,
            cursorY: buffer.baseY + buffer.cursorY,
            cell: buffer.getLine(current.y)?.getCell(current.x)?.getChars() ?? null,
            chunksHex: receivedBytes.map((b) => b.toString(16).padStart(2, "0")).join(""),
            tail: tail(pane, 4),
          };
      terminal.input("\u007f");
      resolve({
        key,
        ambiguous,
        inputAt: performance.timeOrigin + started,
        firstOutputAt,
        echoOutputAt: matchedEcho?.outputAt ?? null,
        echoMessageIndex: matchedEcho?.messageIndex ?? null,
        echoParsedAt: matchedEcho?.parsedAt ?? null,
        finishedAt: performance.timeOrigin + finished,
        rendered: painted,
        latencyMs: finished - started,
        ...(timeoutDebug && { timeoutDebug }),
      });
    };
    const rendered = terminal.onRender(({ start, end }) => {
      if (!matchedTarget) return;
      const renderedRow = matchedTarget.y - buffer.viewportY;
      if (
        matchedEcho &&
        matchedEcho === matchedTarget.cellEcho &&
        start <= renderedRow &&
        renderedRow <= end &&
        matchesCell(matchedTarget) &&
        matchesCursor(matchedTarget)
      )
        finish(true);
    });
    // A missed echo still counts against the latency budget.
    const timer = setTimeout(() => finish(false), 2000);
    const started = performance.now();
    terminal.input(key);
  });
}

function type(controller: Pick<TerminalController, "terminal">, line: string): void {
  controller.terminal.input(`${line}\r`);
}

/** Logs a milestone through the given pane's shell, for a run that gets stuck. */
export function note(controller: Pick<TerminalController, "terminal">, text: string): void {
  const marker = `note${++noteNumber}`;
  pendingNotes.set(controller.terminal, marker);
  type(controller, `xtask flood note ${toHex(`${new Date().toISOString()} ${text}`)} ${marker}`);
}

let calibrationId = 0;

type QuietPane = Pick<TerminalController, "terminal" | "benchmarkOutput"> &
  Partial<Pick<TerminalController, "benchmarkChannel" | "sessionId">>;

async function calibrate(quiet: QuietPane | undefined) {
  const channel = quiet?.benchmarkChannel;
  const id = quiet?.sessionId;
  if (channel === undefined || id === undefined) return null;
  return calibrateBenchmarkEcho(id, channel, ++calibrationId);
}

export async function scenario(
  name: string,
  quiet: QuietPane | undefined,
  watched: TerminalController | undefined,
  start: () => void,
  done: (() => boolean) | readonly Pick<TerminalController, "terminal">[],
  timeoutMs: number,
  captureCoverage = false,
  floodPanes: readonly FloodPane[] = [],
): Promise<ScenarioResult> {
  const clockStart = await calibrate(quiet);
  const counter = new FrameCounter();
  let workFinished = Number.POSITIVE_INFINITY;
  // WebKit can deliver a frame with an old display timestamp. Keep its nominal
  // interval for the ordinary frame budget and use delivery time for wall-clock boundaries.
  const tick = (displayAt: number) => {
    const deliveredAt = performance.now();
    counter.tick(captureCoverage ? deliveredAt : displayAt);
    return deliveredAt;
  };
  const firstFrame = await new Promise<number>((resolve) =>
    requestAnimationFrame((at) => resolve(tick(at))),
  );
  const initial = floodPanes.map(({ outputSeen, rendererKind }) => ({ outputSeen, rendererKind }));
  let measured: ScenarioResult["floodPanes"];
  const measureOutput = () => {
    measured = floodPanes.map(({ outputSeen, rendererKind }, i) => ({
      parsedBytes: outputSeen - initial[i]!.outputSeen,
      rendererStart: initial[i]!.rendererKind,
      rendererEnd: rendererKind,
    }));
  };
  let lastDelivered = firstFrame;
  let finishAfterPaint: ((at: number) => void) | undefined;
  const frame = (displayAt: number) => {
    lastDelivered = tick(displayAt);
    const finish = finishAfterPaint;
    if (!finish) pendingFrame = requestAnimationFrame(frame);
    else if (displayAt >= workFinished) finish(lastDelivered);
    else {
      // The pending callback can predate a stall at completion. The next refresh
      // accounts for that gap even when the nominal clock stays behind delivery.
      pendingFrame = requestAnimationFrame((at) => {
        lastDelivered = tick(at);
        finish(lastDelivered);
      });
    }
  };
  let pendingFrame = requestAnimationFrame(frame);
  const startedAt = performance.timeOrigin + firstFrame;
  const probes: (ProbeTiming & { index: number })[] = [];
  let completed = false;
  let end: number;
  const stop = () => {
    if (workFinished !== Number.POSITIVE_INFINITY) return;
    workFinished = performance.now();
    if (captureCoverage) {
      cancelAnimationFrame(pendingFrame);
      counter.finish(workFinished);
      // Completion may precede the outstanding input probe by hundreds of ms.
      measureOutput();
    }
  };
  const complete = () => {
    completed = true;
    stop();
  };
  const stopObserving =
    typeof done === "function" ? undefined : observeMixedCompletion(done, complete);
  try {
    start();
    const until = performance.now() + timeoutMs;
    let nextNote = performance.now() + 60_000;
    while (performance.now() < until) {
      if (completed) break;
      if (quiet && watched && performance.now() > nextNote) {
        nextNote += 60_000;
        const last = tail(watched, 1).slice(0, 60);
        note(
          quiet,
          `${name}: ${probes.length} probes, ${counter.frames} frames, last line ${JSON.stringify(last)}`,
        );
      }
      // oxlint-disable-next-line no-await-in-loop -- one probe at a time, 250 ms apart
      if (quiet) probes.push({ index: probes.length, ...(await probe(quiet)) });
      if (typeof done === "function" && done()) complete();
      if (completed) break;
      // oxlint-disable-next-line no-await-in-loop -- paces the probes
      await sleep(250);
    }
    stop();
    end = workFinished;
    if (!captureCoverage) {
      end = await new Promise<number>((resolve) => {
        finishAfterPaint = resolve;
      });
      measureOutput();
    }
  } finally {
    cancelAnimationFrame(pendingFrame);
    stopObserving?.();
  }
  const { latencyMs, p99Probe, lastProbe } = summarizeProbes(probes);
  const firstTimeout = probes.find((p) => !p.rendered);
  const endedAt = performance.timeOrigin + end;
  if (quiet && probes.length) {
    const timing = {
      clockStart,
      clockEnd: await calibrate(quiet),
      completionObservedAt: completed ? performance.timeOrigin + workFinished : null,
      lastFrameAt: performance.timeOrigin + lastDelivered,
      endedAt,
      p99Probe,
      lastProbe,
      ...(firstTimeout && { firstTimeout }),
    };
    note(quiet, `${name} timing: ${JSON.stringify(timing)}`);
  }
  return {
    name,
    startedAt,
    endedAt,
    frames: counter.frames,
    droppedShare: counter.droppedShare,
    maxGapMs: counter.maxGapMs,
    ...(measured?.length && { floodPanes: measured }),
    latencyMs,
    completed,
    ...(captureCoverage && {
      coverage: {
        droppedFrames: counter.dropped,
        emptyRefreshSlots: counter.emptyRefreshSlots,
        frameTailMs: end - lastDelivered,
        observedInputs: probes.length,
        firstInputAt: probes[0]?.inputAt ?? null,
        lastInputAt: probes.at(-1)?.inputAt ?? null,
        maxInputGapMs: probes.reduce(
          (max, p, i) => Math.max(max, p.inputAt - (probes[i - 1]?.inputAt ?? p.inputAt)),
          0,
        ),
      },
    }),
  };
}

export async function runBenchmark(shell: Workbench): Promise<void> {
  const { __sessionLoad: load } = window as Window & { __sessionLoad?: SessionLoad };
  if (load) {
    try {
      await openLoadTerminals(shell, load);
    } catch (error) {
      load.error = String(error);
    }
    return;
  }
  let reporter: TerminalController | undefined;
  try {
    await measure(shell, (pane) => {
      reporter = pane;
    });
  } catch (error) {
    if (!reporter) throw error;
    const message = error instanceof Error ? error.message : String(error);
    note(reporter, `Benchmark stopped: ${message}`);
    type(reporter, `xtask flood report ${toHex(JSON.stringify({ error: message }))}`);
  }
}

interface SessionLoad {
  baseline?: number;
  panes?: { id: number; cols: number; rows: number }[];
  error?: string;
}

/** Keep every ordinary tab and its PTY alive while the native fixture measures the list. */
async function openLoadTerminals(shell: Workbench, load: SessionLoad) {
  shell.savedWorkspaces.closeStart(false);
  shell.windowLayout.setSidebarForm("tree");
  shell.agentSessions?.setCollapsed(false);
  const panes: NonNullable<SessionLoad["panes"]> = [];
  for (let n = 0; n < 64; n++) {
    if (n > 0 || !shell.workspace.activeTab) {
      // oxlint-disable-next-line no-await-in-loop -- mount each real tab before opening the next
      const opened = await shell.tabs.newLocalTerminal();
      if (!opened.ok) throw new Error(opened.reason);
    }
    const tab = shell.workspace.activeTab!;
    const pane = () => shell.workspace.terminal(tab.focused);
    // oxlint-disable-next-line no-await-in-loop -- session ids are assigned after the native PTY opens
    if (!(await waitFor(() => pane()?.sessionId !== undefined, 10_000))) {
      throw new Error(`Terminal ${n + 1} did not open`);
    }
    const terminal = pane()!;
    if (terminal.spec.kind !== "local") throw new Error("Session load requires a local PTY");
    panes.push({
      id: terminal.sessionId!,
      cols: terminal.terminal.cols,
      rows: terminal.terminal.rows,
    });
    if (n === 0) {
      // No polling in the webview while the runner samples one quiet terminal.
      const sampled = new Promise<void>((done) =>
        window.addEventListener("session-load-baseline", () => done(), { once: true }),
      );
      load.baseline = terminal.sessionId!;
      // oxlint-disable-next-line no-await-in-loop -- compare the first tab with the full load
      await sampled;
    }
  }
  load.panes = panes;
}

export async function withAnimatedSpinner(inspector: Element, workload: () => Promise<void>) {
  const host = document.createElement("div");
  host.className = "tm-bench-spinner";
  inspector.prepend(host);
  const spinner = createRoot(host);
  try {
    spinner.render(createElement(Spinner));
    let firstTransform: string | undefined;
    const turning = await waitFor(() => {
      const arc = host.querySelector(".tm-spinner-arc");
      if (!arc || !isVisible(arc)) return false;
      const style = getComputedStyle(arc);
      if (style.animationName !== "tm-spin" || style.animationPlayState !== "running") return false;
      firstTransform ??= style.transform;
      return style.transform !== firstTransform;
    }, 3000);
    if (!turning) {
      const arc = host.querySelector(".tm-spinner-arc");
      const style = arc && getComputedStyle(arc);
      const rect = arc?.getBoundingClientRect();
      throw new Error(
        `The busy spinner did not turn in the Inspector: ${JSON.stringify({
          animation: style?.animationName,
          playState: style?.animationPlayState,
          size: rect ? [rect.width, rect.height] : null,
          transform: style?.transform,
          systemReducedMotion: window.matchMedia("(prefers-reduced-motion: reduce)").matches,
          appMotion: document.documentElement.getAttribute("data-motion"),
        })}`,
      );
    }
    await workload();
  } finally {
    spinner.unmount();
    host.remove();
  }
}

function floodFinished(pane: Pick<TerminalController, "terminal">, marker: string): boolean {
  return tail(pane)
    .split("\n")
    .some((line) => line.trim().startsWith(`flood-done ${marker} `));
}

/** The final parsed marker ends the workload, including during a probe or its pacing timer. */
function observeMixedCompletion(
  floods: readonly Pick<TerminalController, "terminal">[],
  complete: () => void,
) {
  const waiting = new Set(floods);
  const observers = floods.map((pane) =>
    pane.terminal.onWriteParsed(() => {
      if (waiting.has(pane) && floodFinished(pane, "mixed")) {
        waiting.delete(pane);
        if (waiting.size === 0) complete();
      }
    }),
  );
  return () => {
    for (const observer of observers) observer.dispose();
  };
}

export function mixedFlooding(floods: readonly Pick<TerminalController, "terminal">[]): boolean {
  return (
    floods.length === 3 &&
    floods.every(
      (p) =>
        p.terminal.element?.isConnected &&
        p.terminal.element.checkVisibility({ opacityProperty: true, visibilityProperty: true }) &&
        isVisible(p.terminal.element) &&
        !floodFinished(p, "mixed") &&
        tail(p).split("\n").includes("y"),
    )
  );
}

async function measure(
  shell: Workbench,
  setReporter: (pane: TerminalController) => void,
): Promise<void> {
  shell.savedWorkspaces.closeStart(false);
  shell.windowLayout.setSidebarForm("tree");
  shell.agentSessions?.setCollapsed(false);
  const workspace = shell.workspace;
  if (!workspace.activeTab) {
    const opened = await shell.tabs.newLocalTerminal();
    if (!opened.ok) throw new Error(opened.reason);
  }
  const first = (): TerminalController | undefined => {
    const tab = workspace.activeTab;
    return tab ? workspace.terminal(tab.focused) : undefined;
  };
  let firstOutputAt = Number.NaN;
  await waitFor(() => first() !== undefined, 10_000);
  const firstPane = first();
  if (!firstPane || firstPane.spec.kind !== "local")
    throw new Error("The benchmark needs a local shell");
  setReporter(firstPane);
  const stamp = firstPane.terminal.onWriteParsed(() => {
    firstOutputAt = epoch();
    stamp.dispose();
  });
  if (tail(firstPane).trim() !== "") {
    stamp.dispose();
    firstOutputAt = epoch();
  } else if (!(await waitFor(() => Number.isFinite(firstOutputAt), 30_000))) {
    throw new Error("The first terminal produced no output");
  }
  await sleep(2000);
  note(firstPane, `first output; visibility ${document.visibilityState}`);
  if (
    !(await waitFor(
      () =>
        [
          'aside[aria-label="Hosts"]',
          'section[aria-label="Agents"] button[aria-expanded="true"]',
          'section[aria-label="Project Inspector"]',
        ].every((selector) => isVisible(document.querySelector(selector))),
      5000,
    ))
  ) {
    throw new Error(
      "Full shell unavailable: Hosts, expanded Agents and docked Inspector must be visible",
    );
  }
  // Idle time for the CI script's memory sample.
  await sleep(30_000);
  const idleUntil = epoch();

  shell.commands.run("pane.splitRight");
  shell.commands.run("pane.splitDown");
  const tab = workspace.activeTab!;
  workspace.focusPane(paneIds(tab.root)[0]!);
  shell.commands.run("pane.splitDown");
  const ids = paneIds(workspace.activeTab!.root);
  if (ids.length !== 4) {
    throw new Error("The benchmark needs four terminal panes");
  }
  const panes = ids.map((id) => workspace.terminal(id)!);
  const quiet = panes.at(-1)!;
  const floods = panes.slice(0, 3);
  // Keys go to the quiet pane, so that is where a user's focus would be.
  workspace.focusPane(ids.at(-1)!);
  // Every shell prints its prompt before anything is typed.
  if (!(await waitFor(() => panes.every((pane) => tail(pane).trim() !== ""), 30_000))) {
    throw new Error(
      "The benchmark needs four ready terminals: a pane did not produce its initial prompt",
    );
  }
  // The other three panes may be busy running flood commands from here on.
  setReporter(quiet);
  await sleep(3000);
  note(
    quiet,
    `four panes, ${quiet.terminal.cols} x ${quiet.terminal.rows}; focus ${document.hasFocus()}, ${document.visibilityState}`,
  );
  await sleep(1000);

  if (import.meta.env.MODE === "bench-mixed") {
    const { mixedLoad } = await import("./mixed.ts");
    const report = await mixedLoad(
      shell,
      panes,
      () =>
        scenario(
          "60 s flood in three panes with a working agent and SFTP download",
          quiet,
          undefined,
          () => {
            for (const p of floods) type(p, "xtask flood yes 60 mixed");
          },
          floods,
          120_000,
          true,
          floods,
        ),
      () => mixedFlooding(floods),
    );
    type(quiet, `xtask flood report ${toHex(JSON.stringify(report))}`);
    return;
  }

  const results: ScenarioResult[] = [];
  // The display's own pace with nothing to parse: the baseline the other
  // scenarios' frame counts are read against. A virtual display may not
  // keep 60 Hz even idle.
  // The page's pace with the whole UI hidden: nothing of Tauminus to paint.
  // Against the idle run it splits the display's limit from the app's cost.
  const root = document.getElementById("root");
  if (root) root.style.visibility = "hidden";
  const blankUntil = performance.now() + 10_000;
  results.push(
    await scenario(
      "blank page for 10 s",
      undefined,
      floods[0],
      () => {},
      () => performance.now() > blankUntil,
      12_000,
    ),
  );
  if (root) root.style.visibility = "";
  // What redraws while nothing happens: renders and resizes per pane.
  const counts = panes.map(() => ({ renders: 0, resizes: 0 }));
  const counters = panes.flatMap((pane, i) => [
    pane.terminal.onRender(() => {
      counts[i]!.renders += 1;
    }),
    pane.terminal.onResize(() => {
      counts[i]!.resizes += 1;
    }),
  ]);
  const idleUntilAt = performance.now() + 10_000;
  results.push(
    await scenario(
      "full shell idle for 10 s",
      undefined,
      floods[0],
      () => {},
      () => performance.now() > idleUntilAt,
      12_000,
    ),
  );
  for (const counter of counters) counter.dispose();
  note(quiet, `idle redraws per pane: ${JSON.stringify(counts)}`);
  await sleep(1000);
  results.push(
    await scenario(
      "text 500 MiB in one pane",
      quiet,
      floods[0],
      () => type(floods[0]!, "xtask flood text 500 plain"),
      () => floodFinished(floods[0]!, "plain"),
      900_000,
      false,
      [floods[0]!],
    ),
  );
  const textSeconds = /flood-done plain ([\d.]+)/.exec(tail(floods[0]!))?.[1];
  note(quiet, `text done: ${JSON.stringify(results.at(-1))}`);
  await sleep(30_000);
  const reducedMotionRequested =
    window.matchMedia("(prefers-reduced-motion: reduce)").matches ||
    document.documentElement.getAttribute("data-motion") === "reduced";
  const inspector = document.querySelector('section[aria-label="Project Inspector"]');
  if (!inspector) throw new Error("The benchmark needs the Project Inspector for the spinner");
  await withAnimatedSpinner(inspector, async () => {
    note(
      quiet,
      `showing the busy spinner: animated; reduced motion requested: ${reducedMotionRequested}`,
    );
    results.push(
      await scenario(
        "text 500 MiB with busy spinner",
        quiet,
        floods[0],
        () => type(floods[0]!, "xtask flood text 500 spinner"),
        () => floodFinished(floods[0]!, "spinner"),
        900_000,
        false,
        [floods[0]!],
      ),
    );
  });
  await sleep(30_000);
  for (const round of [1, 2, 3]) {
    const marker = `round${round}`;
    results.push(
      // oxlint-disable-next-line no-await-in-loop -- rounds run one after the other
      await scenario(
        `yes for 60 s in three panes, round ${round}`,
        quiet,
        floods[0],
        () => {
          for (const pane of floods) type(pane, `xtask flood yes 60 ${marker}`);
        },
        () => floods.every((pane) => floodFinished(pane, marker)),
        120_000,
        false,
        floods,
      ),
    );
    note(quiet, `yes round ${round} done: ${JSON.stringify(results.at(-1))}`);
    // oxlint-disable-next-line no-await-in-loop -- the rest between rounds
    await sleep(30_000);
  }

  await finishBenchmark(shell, quiet, floods[0]!, {
    firstOutputAt,
    idleUntil,
    textSeconds: textSeconds ? Number(textSeconds) : null,
    reducedMotionRequested,
    scenarios: results,
  });
}

/** Publish the completed terminal scenarios even when the editor workload fails. */
export async function finishBenchmark(
  shell: Workbench,
  quiet: TerminalController,
  neighbour: TerminalController,
  terminal: {
    firstOutputAt: number;
    idleUntil: number;
    textSeconds: number | null;
    reducedMotionRequested: boolean;
    scenarios: ScenarioResult[];
  },
) {
  let editor;
  try {
    const { editorBenchmark } = await import("./editor.tsx");
    const slot = quiet.terminal.element;
    if (!slot) throw new Error("The editor benchmark needs a visible terminal");
    editor = await editorBenchmark(shell, slot, neighbour, async () => {
      type(neighbour, "xtask flood text 100 editor");
      if (!(await waitFor(() => floodFinished(neighbour, "editor"), 300_000)))
        throw new Error("The editor's 100 MiB flood did not finish");
    });
  } catch (error) {
    editor = { error: error instanceof Error ? error.message : String(error) };
  }
  const report = {
    ...terminal,
    editor,
    userAgent: navigator.userAgent,
    grid: { cols: quiet.terminal.cols, rows: quiet.terminal.rows },
    spinnerMode: "animated",
    finishedAt: epoch(),
  };
  type(quiet, `xtask flood report ${toHex(JSON.stringify(report))}`);
}
