// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import "./orchestration.css";
import { afterEach, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import {
  type listOrchestras,
  readWorkerTerminal,
  sendOrchestra,
  sendWorkerKeys,
  stopOrchestra,
  type OrchestraNode,
  type WorkerTerminalPage,
} from "@/ipc/orchestra.ts";
import { Runs } from "./Runs.tsx";

vi.mock("@/ipc/orchestra.ts", () => ({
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

it("opens the sidebar worker, preserves the result draft and scopes stop and send", async () => {
  const worker = node("target");
  const other = node("other", { phase: "completed" });
  read.mockImplementation(async (_run, _id, offset) =>
    offset ? frame("", { offset }) : frame("Prompt"),
  );
  const view = await render(runs([other, worker], 2));
  await expect.poll(() => rows()?.textContent).toContain("Prompt");
  expect(read).toHaveBeenNthCalledWith(1, "batch", "target", 0);
  expect(rows()?.children).toHaveLength(28);
  const details = page.getByRole("region", { name: "Agent results" }).element();
  expect(details.textContent).toContain("Build / sample/coder");
  expect(details.textContent).toContain("review  /srv/app");
  await click("Stop worker");
  expect(stopOrchestra).toHaveBeenCalledExactlyOnceWith("batch", "target");
  await click("Result");
  expect(rows()).toBeNull();
  const message = page.getByRole("textbox", { name: "Message to Worker 2" });
  await userEvent.fill(message, "Explain the result");
  await expect.element(button("Send")).toHaveAttribute("aria-disabled", "true");
  await click("Diff");
  expect(details.textContent).toContain("+new");
  await click("Terminal");
  await expect.poll(() => rows()?.textContent).toContain("Prompt");
  await click("Compare results");
  expect(rows()).toBeNull();
  await click(/^Worker 2 /u);
  await expect.poll(() => rows()?.textContent).toContain("Prompt");

  await view.rerender(runs([other, { ...worker, phase: "completed", output: "Done" }], 2));
  expect(rows()).toBeNull();
  await expect.element(page.getByText("Done", { exact: true })).toBeVisible();
  await expect.element(message).toHaveValue("Explain the result");
  await click("Send");
  expect(sendOrchestra).toHaveBeenCalledExactlyOnceWith("batch", "target", "Explain the result");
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

it("goes straight to results if the worker detached before its first screen arrived", async () => {
  read.mockResolvedValue(frame("Finished", { live: false }));
  await render(runs([node("worker")]));
  await expect.poll(() => refresh.mock.calls.length).toBe(1);
  await expect.element(button("Result")).toHaveAttribute("aria-pressed", "true");
  expect(rows()).toBeNull();
  expect(read).toHaveBeenCalledExactlyOnceWith("batch", "worker", 0);
});

it("stops live polling on detach and replays all retained pages as read-only history", async () => {
  const worker = node("worker");
  read
    .mockResolvedValueOnce(frame("Live"))
    .mockResolvedValueOnce(frame("", { live: false, offset: 4 }));
  const view = await render(runs([worker]));
  await expect.poll(() => refresh.mock.calls.length).toBe(1);
  await expect.poll(rows).toBeNull();
  await view.rerender(runs([{ ...worker, phase: "stopped", output: "Stopped reply" }]));
  const full = "Earlier".padEnd(32 * 1024, "\x00");
  read
    .mockClear()
    .mockResolvedValueOnce(frame(full, { live: false, reset: true }))
    .mockResolvedValueOnce(frame("Latest", { live: false, offset: full.length + 6 }));
  await click("History");
  await expect.poll(() => rows()?.textContent).toContain("EarlierLatest");
  expect(input().readOnly).toBe(true);
  input().focus();
  await userEvent.keyboard("z");
  expect(sendWorkerKeys).not.toHaveBeenCalled();
  expect(read.mock.calls.map((call) => call[2])).toEqual([0, full.length]);
  await click("Result");
  await expect.element(page.getByText("Stopped reply")).toBeVisible();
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
  await click("Result");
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
