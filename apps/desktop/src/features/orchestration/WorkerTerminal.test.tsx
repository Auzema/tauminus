// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import "./orchestration.css";
import { afterEach, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import {
  type deleteOrchestraWorker,
  type listOrchestras,
  readWorkerTerminal,
  sendOrchestra,
  sendWorkerKeys,
  stopOrchestra,
  type OrchestraNode,
  type WorkerTerminalPage,
} from "@/ipc/orchestra.ts";
import { Runs } from "./Runs.tsx";
import { WorkerTerminal } from "./WorkerTerminal.tsx";

vi.mock("@/ipc/orchestra.ts", () => ({
  deleteOrchestraWorker: vi.fn<typeof deleteOrchestraWorker>(),
  listOrchestras: vi.fn<typeof listOrchestras>(),
  readWorkerTerminal: vi.fn<typeof readWorkerTerminal>(),
  sendWorkerKeys: vi.fn<typeof sendWorkerKeys>(),
  stopOrchestra: vi.fn<typeof stopOrchestra>(),
  sendOrchestra: vi.fn<typeof sendOrchestra>(),
}));

const read = vi.mocked(readWorkerTerminal);
const refresh = vi.fn<() => void>();
const button = (name: string | RegExp) =>
  page.getByRole("button", { name, exact: typeof name === "string" });
const click = (name: string | RegExp) => userEvent.click(button(name));
const rows = () => document.querySelector(".worker-terminal .xterm-rows");
const input = () => document.querySelector<HTMLTextAreaElement>(".worker-terminal textarea")!;

afterEach(() => {
  vi.restoreAllMocks();
  vi.resetAllMocks();
});

function node(id: string, options: Partial<OrchestraNode> = {}): OrchestraNode {
  return {
    id,
    cli: "codex",
    projectId: "project",
    hostId: "remote",
    model: "sample/coder",
    fallbackModels: [],
    phase: "running",
    terminal: true,
    output: "",
    error: "",
    events: [],
    branch: "review",
    path: "/srv/app",
    diff: "-old\n+new",
    startedMs: 1,
    ...options,
  };
}

function runs(workers: OrchestraNode[], initialNode = 1) {
  const run = {
    id: "batch",
    prompt: "Check this change",
    workers,
    parent: node("parent", { phase: "completed", terminal: false, output: "Summary" }),
  };
  return (
    <Runs
      state={{ runs: [run], loading: false, error: "", refresh }}
      selected={run.id}
      initialNode={initialNode}
      hosts={[{ id: "remote", name: "Build", connected: true, prod: false }]}
      pick={vi.fn<(id: string) => void>()}
    />
  );
}

function frame(bytes: string, options: Partial<WorkerTerminalPage> = {}): WorkerTerminalPage {
  return {
    generation: 7,
    offset: bytes.length,
    reset: false,
    data: btoa(bytes),
    live: true,
    cols: 100,
    rows: 28,
    ...options,
  };
}

it("keeps the selected worker's terminal and draft through completion and scopes stop and send", async () => {
  const worker = node("target");
  const other = node("other", { phase: "completed" });
  read.mockImplementation(async (_run, _id, offset) =>
    offset ? frame("", { offset }) : frame("Prompt"),
  );
  const view = await render(runs([other, worker], 2));
  await expect.poll(() => rows()?.textContent).toContain("Prompt");
  expect(read).toHaveBeenNthCalledWith(1, "batch", "target", 0);
  expect(rows()?.children).toHaveLength(28);
  const details = page.getByRole("region", { name: "Agent details" }).element();
  expect(details.textContent).toContain("Build / sample/coder");
  expect(details.textContent).toContain("review  /srv/app");
  await click("Stop worker");
  expect(stopOrchestra).toHaveBeenCalledExactlyOnceWith("batch", "target");
  const field = input();
  const message = page.getByRole("textbox", { name: "Message to Worker 2" });
  await userEvent.fill(message, "Explain the result");
  await expect.element(button("Send")).toHaveAttribute("aria-disabled", "true");
  expect(button("Delete worker").elements()).toHaveLength(0);
  expect(button(/^(History|Result|Diff|Terminal|Compare results)$/u).elements()).toHaveLength(0);

  await view.rerender(runs([other, { ...worker, phase: "completed", output: "Done" }], 2));
  expect(input()).toBe(field);
  expect(field.readOnly).toBe(true);
  expect(rows()?.textContent).toContain("Prompt");
  expect(details.textContent).not.toMatch(/Done|\+new/u);
  expect(button(/^(History|Result|Diff|Terminal|Compare results)$/u).elements()).toHaveLength(0);
  await expect.element(button("Delete worker")).toBeVisible();
  await expect.element(message).toHaveValue("Explain the result");
  await click("Send");
  expect(sendOrchestra).toHaveBeenCalledExactlyOnceWith(
    "batch",
    "target",
    "Explain the result",
    false,
  );
});

it("sends only trusted keys, in order, and ignores device replies, clipboard commands and paste", async () => {
  const output = "\x1b[6n\x1b]52;c;ZGF0YQ==\x07\x1b]52;c;?\x07Ready";
  read.mockImplementation(async (_run, _id, offset) =>
    offset ? frame("", { offset }) : frame(output, { reset: true }),
  );
  let release!: () => void;
  vi.mocked(sendWorkerKeys).mockReturnValueOnce(
    new Promise<void>((resolve) => {
      release = resolve;
    }),
  );
  await render(runs([node("worker")]));
  await expect.poll(() => rows()?.textContent).toContain("Ready");
  const field = input();
  field.focus();
  field.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", keyCode: 13, bubbles: true }));
  const clipboard = new DataTransfer();
  clipboard.setData("text/plain", "unreviewed\n");
  const paste = new ClipboardEvent("paste", {
    bubbles: true,
    cancelable: true,
    clipboardData: clipboard,
  });
  field.dispatchEvent(paste);
  expect(paste.defaultPrevented).toBe(true);
  expect(sendWorkerKeys).not.toHaveBeenCalled();
  await userEvent.keyboard("y{ArrowUp}{Enter}");
  expect(sendWorkerKeys).toHaveBeenCalledExactlyOnceWith("batch", "worker", 7, "y");
  release();
  await expect
    .poll(() => vi.mocked(sendWorkerKeys).mock.calls)
    .toEqual([
      ["batch", "worker", 7, "y"],
      ["batch", "worker", 7, "\x1b[A"],
      ["batch", "worker", 7, "\r"],
    ]);
});

it("reads sequential byte offsets, resets the grid and binds new keys to the new generation", async () => {
  let restart!: (page: WorkerTerminalPage) => void;
  read
    .mockResolvedValueOnce(frame("old\xe2", { reset: true, offset: 105 }))
    .mockResolvedValueOnce(frame("\x82\xac\x1b]52;", { offset: 112 }))
    .mockReturnValueOnce(
      new Promise((resolve) => {
        restart = resolve;
      }),
    )
    .mockResolvedValue(frame("", { generation: 8, offset: 303 }));
  await render(runs([node("worker")]));
  await expect.poll(() => rows()?.textContent).toContain("old€");
  await expect.poll(() => read.mock.calls.map((call) => call[2])).toEqual([0, 105, 112]);
  let release!: () => void;
  vi.mocked(sendWorkerKeys).mockReturnValueOnce(
    new Promise<void>((resolve) => {
      release = resolve;
    }),
  );
  input().focus();
  await userEvent.keyboard("ab");
  expect(sendWorkerKeys).toHaveBeenCalledExactlyOnceWith("batch", "worker", 7, "a");
  restart(frame("new", { generation: 8, reset: true, offset: 303 }));
  await expect.poll(() => rows()?.textContent).toContain("new");
  expect(rows()?.textContent).not.toContain("old");
  release();
  input().focus();
  await userEvent.keyboard("x");
  expect(sendWorkerKeys).toHaveBeenCalledTimes(2);
  expect(sendWorkerKeys).toHaveBeenLastCalledWith("batch", "worker", 8, "x");
});

it("distinguishes a worker waiting for input from a queued sibling in Runs", async () => {
  const target = node("worker-7", { cli: "antigravity", needsInput: true });
  const queueReason = "Waiting for a slot on the remote host.";
  const queued = node("worker-8", { phase: "queued", terminal: false, queueReason });
  read.mockImplementation(async (_run, _id, offset) =>
    offset ? frame("", { offset }) : frame("Do you trust the contents of this project?"),
  );
  const view = await render(runs([target, queued]));
  const details = page.getByRole("region", { name: "Agent details" });
  const waiting = button(/^Worker 7 /u).getByText("Needs input", { exact: true });
  await expect.element(waiting).toBeVisible();
  await expect
    .element(details.getByText("Build / sample/coder / Needs input", { exact: true }))
    .toBeVisible();
  await expect.element(button("Stop worker")).toBeVisible();
  await expect.poll(() => rows()?.textContent?.replaceAll("\u00a0", " ")).toContain("Do you trust");
  await expect.poll(() => input().readOnly).toBe(false);
  await click(/^Worker 8 /u);
  await expect.element(waiting).toBeVisible();
  await expect.element(details.getByText(queueReason, { exact: true })).toBeVisible();
  await expect.element(button("Stop worker")).toBeVisible();
  expect(rows()).toBeNull();
  expect(read.mock.calls.every((call) => call[1] === target.id)).toBe(true);
  await view.rerender(
    runs([
      { ...target, phase: "completed" },
      { ...queued, queueReason: "  " },
    ]),
  );
  await expect.element(waiting).not.toBeInTheDocument();
  await expect.element(button(/^Worker 7 /u).getByText("Completed", { exact: true })).toBeVisible();
  await expect
    .element(details.getByText("Waiting for a free worker slot.", { exact: true }))
    .toBeVisible();
});

it("shows read-only output if the first screen is detached while the list still says running", async () => {
  read.mockResolvedValue(frame("Finished", { live: false }));
  await render(runs([node("worker", { needsInput: true })]));
  await expect.poll(() => refresh.mock.calls.length).toBe(1);
  await expect.poll(() => rows()?.textContent).toContain("Finished");
  await expect.element(page.getByText("Read-only terminal history")).toBeVisible();
  const worker = button(/^Worker 1 /u);
  await expect.element(worker.getByText("Finishing", { exact: true })).toBeVisible();
  expect(worker.element().textContent).not.toContain("Running");
  expect(worker.element().textContent).not.toContain("Needs input");
  expect(button("Stop worker").elements()).toHaveLength(0);
  expect(button("Delete worker").elements()).toHaveLength(0);
  expect(input().readOnly).toBe(true);
  expect(read).toHaveBeenCalledExactlyOnceWith("batch", "worker", 0);
});

it("keeps a detached screen and drains the final pages when the dialog stays open", async () => {
  const full = "Finished".padEnd(32 * 1024, "\x00");
  read
    .mockResolvedValueOnce(frame(full, { live: false, reset: true }))
    .mockResolvedValueOnce(frame("!", { live: false, offset: full.length + 1 }));
  await render(<WorkerTerminal runId="batch" nodeId="worker" live onFinish={refresh} />);
  await expect.poll(() => rows()?.textContent).toContain("Finished!");
  await expect.element(page.getByText("Read-only terminal history")).toBeVisible();
  expect(refresh).toHaveBeenCalledTimes(1);
  expect(input().readOnly).toBe(true);
  expect(input().getAttribute("aria-label")).toBe("Worker terminal history");
  expect(read.mock.calls.map((call) => call[2])).toEqual([0, full.length]);
  input().focus();
  await userEvent.keyboard("x");
  expect(sendWorkerKeys).not.toHaveBeenCalled();
});

it("locks input without resetting the grid if completion overtakes a live read", async () => {
  let deliver!: (page: WorkerTerminalPage) => void;
  read
    .mockResolvedValueOnce(frame("Live"))
    .mockReturnValueOnce(
      new Promise((resolve) => {
        deliver = resolve;
      }),
    )
    .mockResolvedValueOnce(frame("Final", { live: false, offset: 12 }));
  const terminal = (live: boolean) => (
    <WorkerTerminal runId="original" nodeId="worker" live={live} onFinish={refresh} />
  );
  const view = await render(terminal(true));
  await expect.poll(() => read.mock.calls.length).toBe(2);
  const field = input();
  field.focus();
  await view.rerender(terminal(false));
  expect(input()).toBe(field);
  expect(field.readOnly).toBe(true);
  await userEvent.keyboard("x");
  expect(sendWorkerKeys).not.toHaveBeenCalled();
  deliver(frame("Old", { offset: 7 }));
  await expect.poll(() => rows()?.textContent).toContain("LiveOldFinal");
  expect(read.mock.calls.map((call) => call[2])).toEqual([0, 4, 7]);
  expect(refresh).not.toHaveBeenCalled();
  expect(input()).toBe(field);
  expect(field.readOnly).toBe(true);
});

it("stays on the detached terminal and replays all retained pages on reselection", async () => {
  const worker = node("worker");
  read
    .mockResolvedValueOnce(frame("Live"))
    .mockResolvedValueOnce(frame("", { live: false, offset: 4 }));
  const view = await render(runs([worker]));
  await expect.poll(() => refresh.mock.calls.length).toBe(1);
  await expect.element(page.getByText("Read-only terminal history")).toBeVisible();
  const first = input();
  await view.rerender(runs([{ ...worker, phase: "stopped", output: "Stopped reply" }]));
  expect(input()).toBe(first);
  expect(rows()?.textContent).toContain("Live");
  expect(read.mock.calls.map((call) => call[2])).toEqual([0, 4]);
  await click(/^Parent /u);
  expect(rows()).toBeNull();
  const full = "Earlier".padEnd(32 * 1024, "\x00");
  read
    .mockClear()
    .mockResolvedValueOnce(frame(full, { live: false, reset: true }))
    .mockResolvedValueOnce(frame("Latest", { live: false, offset: full.length + 6 }));
  await click(/^Worker 1 /u);
  await expect.poll(() => rows()?.textContent).toContain("EarlierLatest");
  expect(input().readOnly).toBe(true);
  input().focus();
  await userEvent.keyboard("z");
  expect(sendWorkerKeys).not.toHaveBeenCalled();
  expect(read.mock.calls.map((call) => call[2])).toEqual([0, full.length]);
  expect(page.getByText("Stopped reply").elements()).toHaveLength(0);
});

it("opens a fresh terminal for a subsequent turn on the same worker", async () => {
  const worker = node("worker-7", { phase: "completed", output: "Summary only" });
  read
    .mockResolvedValueOnce(frame("Prior turn", { live: false }))
    .mockImplementation(async (_run, _id, offset) =>
      offset ? frame("", { offset, generation: 8 }) : frame("New turn", { generation: 8 }),
    );
  const view = await render(runs([worker]));
  await expect.poll(() => rows()?.textContent).toContain("Prior turn");
  expect(input().readOnly).toBe(true);
  const first = input();
  await view.rerender(runs([{ ...worker, phase: "running", startedMs: 2 }]));
  await expect.poll(() => rows()?.textContent).toContain("New turn");
  expect(input()).not.toBe(first);
  expect(rows()?.textContent).not.toContain("Prior turn");
  await expect.poll(() => input().readOnly).toBe(false);
  expect(read).toHaveBeenNthCalledWith(2, "batch", worker.id, 0);
});

it("ignores a late read after switching workers and skips hidden or unselected terminals", async () => {
  let finishOld!: (page: WorkerTerminalPage) => void;
  read
    .mockReturnValueOnce(
      new Promise((resolve) => {
        finishOld = resolve;
      }),
    )
    .mockImplementation(async (_run, id, offset) => (offset ? frame("", { offset }) : frame(id)));
  const workers = [node("one"), node("two")];
  const view = await render(runs(workers, 0));
  expect(read).not.toHaveBeenCalled();
  await click(/^Worker 1 /u);
  await expect.poll(() => read.mock.calls.length).toBe(1);
  const hidden = vi.spyOn(document, "hidden", "get").mockReturnValue(true);
  document.dispatchEvent(new Event("visibilitychange"));
  await click(/^Worker 2 /u);
  finishOld(frame("stale"));
  expect(read).toHaveBeenCalledExactlyOnceWith("batch", "one", 0);
  hidden.mockReturnValue(false);
  document.dispatchEvent(new Event("visibilitychange"));
  await expect.poll(() => rows()?.textContent).toContain("two");
  expect(rows()?.textContent).not.toContain("stale");
  expect(read).toHaveBeenNthCalledWith(2, "batch", "two", 0);
  await click(/^Parent /u);
  const count = read.mock.calls.length;
  document.dispatchEvent(new Event("visibilitychange"));
  expect(read).toHaveBeenCalledTimes(count);
  await view.unmount();
});

it("keeps the worker grid inside a narrow panel and reconnects without replaying failed input", async () => {
  read.mockImplementation(async (_run, _node, offset) =>
    offset ? frame("", { offset }) : frame("Ready"),
  );
  vi.mocked(sendWorkerKeys).mockRejectedValueOnce(new Error("Worker unavailable."));
  const view = await render(<div style={{ width: 540 }}>{runs([node("worker")])}</div>);
  await expect.poll(() => rows()?.textContent).toContain("Ready");
  const screen = view.container.querySelector<HTMLElement>(".worker-terminal-screen")!;
  expect(screen.scrollWidth).toBeGreaterThan(screen.clientWidth);
  expect(screen.clientWidth).toBeLessThan(540);
  input().focus();
  await userEvent.keyboard("q");
  await expect.element(page.getByRole("alert")).toHaveTextContent("Worker unavailable.");
  expect(input().readOnly).toBe(true);
  await click("Reconnect");
  await expect.poll(() => rows()?.textContent).toContain("Ready");
  expect(sendWorkerKeys).toHaveBeenCalledExactlyOnceWith("batch", "worker", 7, "q");
});

it("keeps the parent's task number for a worker in a later batch", async () => {
  await render(runs([node("worker-7", { phase: "completed", terminal: false })]));
  await expect.element(button(/^Worker 7 /u)).toBeVisible();
  await expect.element(page.getByRole("textbox", { name: "Message to Worker 7" })).toBeVisible();
});
