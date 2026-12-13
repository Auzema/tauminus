// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { EditorView } from "@codemirror/view";
import { createRoot, type Root } from "react-dom/client";

import type { Workbench } from "@/app/workbench.ts";
import { EditorPane } from "@/features/editor/EditorPane.tsx";
import { EditorStore } from "@/features/editor/editor-store.ts";
import { GitDiffTab } from "@/features/inspector/GitDiffTab.tsx";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { FakeGitClient } from "@/ipc/fake-git.ts";
import { FakeProjectFilesClient } from "@/ipc/fake-project-files.ts";
import type { GitDiffHunkView } from "@/ipc/git.ts";

import { FrameCounter, summarize } from "./stats.ts";

const project = "editor-benchmark";
const path = "generated.txt";
const frame = () => new Promise<number>((resolve) => requestAnimationFrame(resolve));
const delay = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/** Sample after the rendering update with the expected glyphs, including later frame callbacks. */
export async function painted(check: () => boolean, timeout = 15_000) {
  const until = performance.now() + timeout;
  do {
    // oxlint-disable-next-line no-await-in-loop -- check the receiver once per display frame
    await frame();
    if (check()) {
      // Animation callbacks run before paint. A task posted here runs after the full update.
      // oxlint-disable-next-line no-await-in-loop -- wait for the candidate frame to complete
      await delay(0);
      if (check()) return performance.now();
    }
  } while (performance.now() < until);
  throw new Error("Timed out waiting for benchmark content to render");
}

type RedrawTarget = Pick<TerminalController["terminal"], "element" | "refresh" | "onRender">;

export async function frameWindow(work: () => Promise<void>, terminal?: RedrawTarget) {
  await frame();
  const start = performance.now();
  const counter = new FrameCounter();
  counter.tick(start);
  const screen = terminal?.element?.querySelector(".xterm-screen");
  let pending = 0;
  let outstanding = false;
  const requestRow = () => {
    if (terminal && !outstanding) {
      outstanding = true;
      terminal.refresh(0, 0);
    }
  };
  const rendered = terminal?.onRender(({ start: first, end: last }) => {
    if (outstanding && first <= 0 && last >= 0) {
      outstanding = false;
      // xterm still emits onRender when its WebGL draw calls have no effect.
      // Look up the current canvas so a restored context or a DOM fallback can count again.
      const canvas = screen?.querySelector<HTMLCanvasElement>(":scope > canvas:last-of-type");
      if (!canvas?.getContext("webgl2")?.isContextLost()) counter.tick(performance.now());
    }
  });
  const count = () => {
    if (terminal) requestRow();
    else counter.tick(performance.now());
    pending = requestAnimationFrame(count);
  };
  try {
    // The renderer queues its next refresh before the probe requests another one.
    requestRow();
    pending = requestAnimationFrame(count);
    await work();
    const end = performance.now();
    counter.finish(end);
    return {
      source: terminal ? "xterm" : "window",
      frames: counter.frames,
      durationMs: end - start,
      droppedShare: counter.droppedShare,
      emptyRefreshSlots: counter.emptyRefreshSlots,
    };
  } finally {
    cancelAnimationFrame(pending);
    rendered?.dispose();
  }
}

function hunks(): GitDiffHunkView[] {
  // 100 distinct edits, separated by unchanged source outside the hunks.
  return Array.from({ length: 100 }, (_value, hunk) => {
    const start = hunk * 32 + 1;
    return {
      header: `@@ -${start},25 +${start},25 @@`,
      oldStart: start,
      oldCount: 25,
      newStart: start,
      newCount: 25,
      lines: [
        ...Array.from({ length: 25 }, (_, n) => ({
          kind: "deletion" as const,
          oldLine: start + n,
          newLine: null,
          text: `before ${start + n}`,
          noNewline: false,
        })),
        ...Array.from({ length: 25 }, (_, n) => ({
          kind: "addition" as const,
          oldLine: null,
          newLine: start + n,
          text: `after ${start + n}`,
          noNewline: false,
        })),
      ],
    };
  });
}

async function diffOpen(host: HTMLElement, wide: boolean) {
  const changes = hunks();
  const git = new FakeGitClient();
  let arrived = NaN;
  git.diff = () => {
    arrived = performance.now();
    return Promise.resolve({
      path,
      origPath: null,
      content: {
        kind: "patch",
        stats: { additions: 2500, deletions: 2500, binary: false },
        hunks: changes,
      },
    });
  };
  host.style.left = "0";
  host.style.width = wide ? "800px" : "620px";
  const root = createRoot(host);
  try {
    root.render(<GitDiffTab git={git} project={project} path={path} />);
    const layout = wide ? "Side by side diff" : "Unified diff";
    const shown = await painted(() => {
      const body = host.querySelector(`[aria-label="${layout}"]`);
      return !!body
        ?.querySelector(wide ? ".cm-merge-b .cm-line" : ".cm-line")
        ?.textContent?.includes("after 1");
    });
    return shown - arrived;
  } finally {
    root.unmount();
  }
}

const reportMs = (value: number) => Math.round(value * 100) / 100;

/** Repeat the workload with observers after the gated measurements. */
async function frameControl(host: HTMLElement, view: EditorView, line: () => HTMLElement | null) {
  const samples = [];
  const messageTimes: number[] = [];
  const channel = new MessageChannel();
  channel.port1.start();
  try {
    for (let i = 0; i < 100; i++) {
      // oxlint-disable-next-line no-await-in-loop -- match the pacing of the gated inputs
      await delay(37 + (i % 13));
      const expected = "x".repeat(i + 1) + "line 1";
      const matches = () =>
        view.state.doc.line(1).text === expected && line()?.textContent === expected;
      const start = performance.now();
      const elapsed = () => performance.now() - start;
      if (!document.execCommand("insertText", false, "x"))
        throw new Error("Diagnostic text input failed");
      const dispatchMs = elapsed();
      const syncReady = matches();
      const micro = Promise.resolve().then(() => ({
        microtaskMs: elapsed(),
        microReady: matches(),
      }));
      const post = frame().then(async () => {
        const firstFrameMs = elapsed();
        const frameReady = matches();
        const messageMs = await new Promise<number | null>((resolve) => {
          channel.port1.addEventListener("message", () => resolve(matches() ? elapsed() : null), {
            once: true,
          });
          channel.port2.postMessage(0);
        });
        return { firstFrameMs, frameReady, messageMs };
      });
      // oxlint-disable-next-line no-await-in-loop -- associate every observer with the same input
      const [microtask, firstFrame, end] = await Promise.all([micro, post, painted(matches)]);
      samples.push({ totalMs: end - start, dispatchMs, syncReady, ...microtask, ...firstFrame });
      if (firstFrame.messageMs !== null) messageTimes.push(firstFrame.messageMs);
    }
  } finally {
    channel.port1.close();
    channel.port2.close();
  }
  const marker = document.createElement("span");
  Object.assign(marker.style, { position: "absolute", top: "0", right: "0", zIndex: "20" });
  marker.textContent = "ready";
  host.append(marker);
  const controls: number[] = [];
  try {
    const rect = marker.getBoundingClientRect();
    if (
      document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2) !== marker
    )
      throw new Error("The frame control is not visible");
    for (let i = 0; i < 100; i++) {
      // oxlint-disable-next-line no-await-in-loop -- use the same cadence as the diagnostic inputs
      await delay(37 + (i % 13));
      const expected = String(i);
      const start = performance.now();
      marker.textContent = expected;
      // oxlint-disable-next-line no-await-in-loop -- observe this mutation before starting the next
      controls.push((await painted(() => marker.textContent === expected)) - start);
    }
  } finally {
    marker.remove();
  }
  // The native report travels through cmd.exe as a single hex-encoded command.
  // Keep one paired sample and aggregates. Preserve full precision for ranking.
  const atP95 = samples.toSorted((a, b) => a.totalMs - b.totalMs)[
    Math.ceil(samples.length * 0.95) - 1
  ]!;
  return {
    inputs: samples.length,
    readyByReturn: samples.filter((s) => s.syncReady).length,
    readyByMicrotask: samples.filter((s) => s.microReady).length,
    readyByFirstFrame: samples.filter((s) => s.frameReady).length,
    matchedMessages: messageTimes.length,
    messageP95Ms: messageTimes.length ? reportMs(summarize(messageTimes).p95) : null,
    spanP95Ms: reportMs(summarize(controls).p95),
    atP95: {
      totalMs: reportMs(atP95.totalMs),
      dispatchMs: reportMs(atP95.dispatchMs),
      microtaskMs: reportMs(atP95.microtaskMs),
      firstFrameMs: reportMs(atP95.firstFrameMs),
      messageMs: atP95.messageMs === null ? null : reportMs(atP95.messageMs),
      syncReady: atP95.syncReady,
      microReady: atP95.microReady,
      frameReady: atP95.frameReady,
    },
  };
}

/** Use one terminal's rectangle for the editor; the neighbouring terminal still receives the flood. */
export async function editorBenchmark(
  shell: Workbench,
  slot: HTMLElement,
  neighbour: Pick<TerminalController, "terminal">,
  flood: () => Promise<void>,
  observeFrames = import.meta.env.VITE_TAUMINUS_BENCH_EDITOR_FRAMES === "1",
) {
  const { left, top, width, height } = slot.getBoundingClientRect();
  const other = neighbour.terminal.element;
  if (!other || width <= 0 || height <= 0) throw new Error("Missing benchmark panes");
  const host = document.createElement("div");
  Object.assign(host.style, {
    position: "fixed",
    zIndex: "10",
    overflow: "hidden",
    background: "var(--tm-pane)",
    left: left + "px",
    top: top + "px",
    width: width + "px",
    height: height + "px",
  });
  document.body.append(host);
  try {
    const rect = other.getBoundingClientRect();
    if (
      !other.contains(
        document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2),
      )
    ) {
      throw new Error("The neighbouring terminal is not visible");
    }
    const files = new FakeProjectFilesClient();
    await files.write(
      project,
      path,
      Array.from({ length: 50_000 }, (_, i) => `line ${i + 1}`).join("\n"),
    );
    const response = await files.read(project, path);
    const line = () => host.querySelector<HTMLElement>(".cm-content .cm-line");
    async function openEditor(root: Root) {
      let arrived = NaN;
      const store = new EditorStore();
      root.render(<EditorPane shell={shell} projectId={project} store={store} />);
      store.open({
        projectId: project,
        projectName: project,
        host: "This computer",
        hostId: null,
        scope: { host: null, root: "/benchmark", context: project },
        path,
        files: {
          read: () => {
            arrived = performance.now();
            return Promise.resolve(response);
          },
          readRange: () => Promise.reject(new Error("Unexpected range read")),
          write: () => Promise.reject(new Error("Unexpected editor save")),
        },
      });
      const shown = await painted(
        () => line()?.textContent === "line 1" && !!line()?.getClientRects().length,
      );
      const content = host.querySelector<HTMLElement>(".cm-content")!;
      const { EditorView } = await import("@codemirror/view");
      const view = EditorView.findFromDOM(content);
      if (!view || view.state.doc.lines !== 50_000)
        throw new Error("Incomplete benchmark document");
      return { view, openMs: shown - arrived };
    }
    const results: {
      openMs?: number;
      keys?: ReturnType<typeof summarize>;
      typing?: Awaited<ReturnType<typeof frameWindow>>;
      cat?: Awaited<ReturnType<typeof frameWindow>>;
      unifiedMs?: number;
      splitMs?: number;
      frameControl?: Awaited<ReturnType<typeof frameControl>> | { error: string };
      errors: string[];
    } = { errors: [] };
    const root = createRoot(host);
    try {
      const { view, openMs } = await openEditor(root);
      results.openMs = openMs;
      view.focus();
      const latencies: number[] = [];
      results.typing = await frameWindow(async () => {
        let prefix = "";
        for (let i = 0; i < 100; i++) {
          // oxlint-disable-next-line no-await-in-loop -- vary input phase within the display interval
          await delay(37 + (i % 13));
          prefix += "x";
          const expected = prefix + "line 1";
          const start = performance.now();
          if (!document.execCommand("insertText", false, "x")) throw new Error("Text input failed");
          // oxlint-disable-next-line no-await-in-loop -- wait for this edit in both document and viewport
          const end = await painted(
            () => view.state.doc.line(1).text === expected && line()?.textContent === expected,
          );
          latencies.push(end - start);
        }
      }, neighbour.terminal);
      results.keys = summarize(latencies);
      let parsed = false;
      const listener = neighbour.terminal.onWriteParsed(() => {
        parsed = true;
      });
      try {
        const cat = await frameWindow(flood, neighbour.terminal);
        if (!parsed) throw new Error("The 100 MiB transfer never reached the neighbouring pane");
        results.cat = cat;
      } finally {
        listener.dispose();
      }
    } catch (error) {
      results.errors.push(String(error));
    } finally {
      root.unmount();
    }
    for (const layout of ["unifiedMs", "splitMs"] as const) {
      try {
        // oxlint-disable-next-line no-await-in-loop -- both layouts use the same work area.
        results[layout] = await diffOpen(host, layout === "splitMs");
      } catch (error) {
        results.errors.push(`${layout}: ${String(error)}`);
      }
    }
    // Reopen the original fixture only after all gate measurements, including both diffs.
    if (observeFrames) {
      host.style.left = left + "px";
      host.style.width = width + "px";
      const diagnosticRoot = createRoot(host);
      try {
        const { view } = await openEditor(diagnosticRoot);
        view.focus();
        // Keep frames running between inputs, as they do during the gated typing workload.
        await frameWindow(async () => {
          results.frameControl = await frameControl(host, view, line);
        }, neighbour.terminal);
      } catch (error) {
        results.frameControl = { error: String(error).slice(0, 160) };
      } finally {
        diagnosticRoot.unmount();
      }
    }
    return results;
  } finally {
    host.remove();
  }
}
