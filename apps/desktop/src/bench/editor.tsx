// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { createRoot } from "react-dom/client";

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

export async function frameWindow(work: () => Promise<void>) {
  const counter = new FrameCounter();
  const start = await frame();
  counter.tick(start);
  let pending = 0;
  let finish: ((at: number) => void) | undefined;
  let finishedAt = Infinity;
  const count = (now: number) => {
    counter.tick(now);
    if (finish && now >= finishedAt) finish(now);
    else pending = requestAnimationFrame(count);
  };
  pending = requestAnimationFrame(count);
  try {
    await work();
    // A frame already queued before the last work can report an older timestamp.
    finishedAt = performance.now();
    const end = await new Promise<number>((resolve) => {
      finish = resolve;
    });
    return { frames: counter.frames, durationMs: end - start, droppedShare: counter.droppedShare };
  } finally {
    cancelAnimationFrame(pending);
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

/** Use one terminal's rectangle for the editor; the neighbouring terminal still receives the flood. */
export async function editorBenchmark(
  shell: Workbench,
  slot: HTMLElement,
  neighbour: Pick<TerminalController, "terminal">,
  flood: () => Promise<void>,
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
    let arrived = NaN;
    const store = new EditorStore();
    const root = createRoot(host);
    const results: {
      openMs?: number;
      keys?: ReturnType<typeof summarize>;
      typing?: Awaited<ReturnType<typeof frameWindow>>;
      cat?: Awaited<ReturnType<typeof frameWindow>>;
      unifiedMs?: number;
      splitMs?: number;
      errors: string[];
    } = { errors: [] };
    try {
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
      const line = () => host.querySelector<HTMLElement>(".cm-content .cm-line");
      const shown = await painted(
        () => line()?.textContent === "line 1" && !!line()?.getClientRects().length,
      );
      const content = host.querySelector<HTMLElement>(".cm-content")!;
      const { EditorView } = await import("@codemirror/view");
      const view = EditorView.findFromDOM(content);
      if (!view || view.state.doc.lines !== 50_000)
        throw new Error("Incomplete benchmark document");
      results.openMs = shown - arrived;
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
      });
      results.keys = summarize(latencies);
      let renders = 0;
      const listener = neighbour.terminal.onRender(() => {
        renders++;
      });
      try {
        const cat = await frameWindow(flood);
        if (!renders)
          throw new Error("The 100 MiB transfer never rendered in the neighbouring pane");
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
    return results;
  } finally {
    host.remove();
  }
}
