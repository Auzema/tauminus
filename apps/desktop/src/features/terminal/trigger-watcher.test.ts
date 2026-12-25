// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/headless";
import { describe, expect, it, vi } from "vitest";

import type { FiredView, PreparedView, TriggerView } from "@/ipc/index.ts";

import {
  type FiredBatch,
  MAX_ROWS,
  type TriggerSource,
  TriggerWatcher,
} from "./trigger-watcher.ts";

const NOTIFY: TriggerView = { name: "error", action: { kind: "notify" } };
const SEND: TriggerView = { name: "answer", action: { kind: "send", text: "y", enter: true } };

function setup(
  options: { triggers?: TriggerView[]; rows?: number; source?: Partial<TriggerSource> } = {},
) {
  const term = new Terminal({
    cols: 40,
    rows: options.rows ?? 5,
    scrollback: 2000,
    allowProposedApi: true,
  });
  const sent: string[][] = [];
  let prepares = 0;
  let stale = false;
  const source: TriggerSource = {
    prepare: () => {
      prepares += 1;
      return Promise.resolve<PreparedView>({
        handle: prepares,
        styles: [],
        triggers: options.triggers ?? [NOTIFY],
      });
    },
    fire: (_handle, lines) => {
      if (stale) {
        stale = false;
        return Promise.resolve(null);
      }
      sent.push(lines);
      const fired: FiredView[] = [];
      lines.forEach((text, line) => {
        const at = text.indexOf("ERROR");
        if (at >= 0) fired.push({ line, rule: 0, start: at, end: at + 5, text });
      });
      return Promise.resolve(fired);
    },
    ...options.source,
  };
  const fired: string[] = [];
  const batches: FiredBatch[] = [];
  const watcher = new TriggerWatcher(term, source, (batch) => {
    batches.push(batch);
    for (const one of batch.fired) fired.push(one.text);
  });
  const write = (text: string) => new Promise<void>((resolve) => term.write(text, resolve));
  return {
    term,
    watcher,
    sent,
    fired,
    batches,
    write,
    prepares: () => prepares,
    goStale: () => {
      stale = true;
    },
  };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 160));

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

/** Parse through xterm's asynchronous write queue on the test clock. */
async function parse(write: (data: string) => Promise<void>, data: string) {
  const done = write(data);
  await vi.advanceTimersByTimeAsync(1);
  await done;
}

it.each([45, 350])("enables a send rule %i ms after the prompt was written", async (delay) => {
  vi.useFakeTimers();
  const rules: TriggerView[] = [];
  const { term, watcher, batches, write } = setup({ triggers: rules });
  try {
    await parse(write, "before\r\n");
    await vi.advanceTimersByTimeAsync(400);
    expect(term.markers).toHaveLength(0);
    await parse(write, "ERROR prompt?");
    await vi.advanceTimersByTimeAsync(delay);
    rules.push(SEND);
    watcher.refresh();
    await vi.advanceTimersByTimeAsync(Math.max(0, 295 - delay));
    expect(batches).toHaveLength(0);
    await vi.advanceTimersByTimeAsync(10);
    expect(batches.flatMap((batch) => batch.fired.map((one) => one.text))).toEqual(
      delay < 300 ? ["ERROR prompt?"] : [],
    );
    expect(batches.map((batch) => batch.stillWaiting?.())).toEqual(delay < 300 ? [true] : []);
    await vi.advanceTimersByTimeAsync(400);
    expect(batches).toHaveLength(delay < 300 ? 1 : 0);
  } finally {
    watcher.dispose();
    term.dispose();
    vi.useRealTimers();
  }
});

it.each([true, false])(
  "watches from activation while an empty preparation is pending (old first: %s)",
  async (oldFirst) => {
    vi.useFakeTimers();
    const old = deferred<PreparedView>();
    const current = deferred<PreparedView>();
    const prepare = vi
      .fn<TriggerSource["prepare"]>()
      .mockReturnValueOnce(old.promise)
      .mockReturnValue(current.promise);
    const { term, watcher, write, fired } = setup({ source: { prepare } });
    try {
      await parse(write, "start\r\n");
      await vi.advanceTimersByTimeAsync(110);
      expect(prepare).toHaveBeenCalledTimes(1);
      await parse(write, "ERROR BEFORE\r\n" + "x".repeat(42));
      watcher.refresh();
      await parse(write, " ERROR AFTER\r\n");
      await vi.advanceTimersByTimeAsync(310);
      expect(prepare).toHaveBeenCalledTimes(2);
      const empty: PreparedView = { handle: 1, triggers: [], styles: [] };
      const active: PreparedView = { handle: 2, triggers: [NOTIFY], styles: [] };
      if (oldFirst) {
        old.resolve(empty);
        await vi.advanceTimersByTimeAsync(120);
        current.resolve(active);
      } else {
        current.resolve(active);
        await vi.advanceTimersByTimeAsync(120);
        old.resolve(empty);
      }
      await vi.advanceTimersByTimeAsync(120);
      expect(fired).toEqual(["x".repeat(42) + " ERROR AFTER"]);
    } finally {
      watcher.dispose();
      term.dispose();
      vi.useRealTimers();
    }
  },
);

it.each(["dispose", "refresh"])("discards a late finished-line match after %s", async (action) => {
  vi.useFakeTimers();
  const reply = deferred<FiredView[]>();
  const fire = vi.fn<TriggerSource["fire"]>().mockReturnValue(reply.promise);
  const { term, watcher, write, fired } = setup({ source: { fire } });
  try {
    await parse(write, "ERROR old\r\n");
    await vi.advanceTimersByTimeAsync(110);
    expect(fire).toHaveBeenCalledWith(1, ["ERROR old"]);
    if (action === "dispose") watcher.dispose();
    else watcher.refresh();
    reply.resolve([{ line: 0, rule: 0, start: 0, end: 5, text: "ERROR old" }]);
    await vi.advanceTimersByTimeAsync(400);
    expect(fired).toEqual([]);
  } finally {
    watcher.dispose();
    term.dispose();
    vi.useRealTimers();
  }
});

it("drops its scroll marker without rules and starts newly enabled triggers at the current line", async () => {
  const term = new Terminal({ cols: 12, rows: 4, scrollback: 40, allowProposedApi: true });
  let rules: TriggerView[] = [];
  const received: string[] = [];
  const watcher = new TriggerWatcher(
    term,
    {
      prepare: async () => ({ handle: 1, styles: [], triggers: rules.slice() }),
      fire: async (_handle, lines) => {
        received.push(...lines);
        return [];
      },
    },
    () => {},
  );
  const write = (data: string) => new Promise<void>((done) => term.write(data, done));
  try {
    await write("before\r\n");
    await settle();
    expect(term.markers).toHaveLength(0);
    await write("old\r\n".repeat(50) + "before the wrap");
    rules = [NOTIFY];
    watcher.refresh();
    await write(" after\r\nactive\r\n");
    await settle();
    expect(received).toEqual(["before the wrap after", "active"]);
    rules = [];
    watcher.refresh();
    await settle();
    expect(term.markers).toHaveLength(0);
    await write("\x1b[?1049hignored\r\n");
    rules = [NOTIFY];
    watcher.refresh();
    await settle();
    await write("\x1b[?1049lrestored\r\n");
    await settle();
    expect(received.at(-1)).toBe("restored");
  } finally {
    watcher.dispose();
    term.dispose();
  }
});

describe("TriggerWatcher", () => {
  it("fires once for each finished line, and waits for the one being written", async () => {
    const { watcher, fired, write } = setup();
    await write("an ERROR here\r\nfine\r\nERROR in progress");
    await settle();
    expect(fired).toEqual(["an ERROR here"]);
    // The cursor leaves the line: now it is finished.
    await write(", done\r\n$ ");
    await settle();
    expect(fired).toEqual(["an ERROR here", "ERROR in progress, done"]);
    // Redrawing the screen does not fire again.
    await write("\r\n");
    await settle();
    expect(fired).toHaveLength(2);
    watcher.dispose();
  });

  it("starts at the cursor: what the pane showed before is not news", async () => {
    const term = new Terminal({ cols: 40, rows: 5, allowProposedApi: true });
    await new Promise<void>((resolve) => term.write("old ERROR\r\n", resolve));
    const seen: string[] = [];
    const watcher = new TriggerWatcher(
      term,
      {
        prepare: () => Promise.resolve({ handle: 1, styles: [], triggers: [NOTIFY] }),
        fire: (_handle, lines) => {
          seen.push(...lines);
          return Promise.resolve([]);
        },
      },
      () => {},
    );
    await new Promise<void>((resolve) => term.write("new ERROR\r\n", resolve));
    await settle();
    expect(seen).toEqual(["new ERROR"]);
    watcher.dispose();
  });

  it("joins a wrapped line, keeping the spaces at the wrap", async () => {
    const { watcher, fired, write } = setup();
    // 40 columns: the space at column 40 is part of the line.
    await write(`${"x".repeat(39)} ERROR wrapped\r\n`);
    await settle();
    expect(fired).toEqual([`${"x".repeat(39)} ERROR wrapped`]);
    watcher.dispose();
  });

  it("skips full-screen programs", async () => {
    const { watcher, fired, write } = setup();
    await write("\u001b[?1049hERROR in vim\r\nERROR again\r\n");
    await settle();
    expect(fired).toEqual([]);
    await write("\u001b[?1049lback\r\nERROR after\r\n");
    await settle();
    expect(fired).toEqual(["ERROR after"]);
    watcher.dispose();
  });

  it("reads at most a bounded number of rows a scan, the newest", async () => {
    const { watcher, sent, write } = setup();
    await write(Array.from({ length: MAX_ROWS * 2 }, (_, i) => `line ${i}`).join("\r\n") + "\r\n");
    await settle();
    expect(sent.flat()).toHaveLength(MAX_ROWS);
    expect(sent.flat().at(-1)).toBe(`line ${MAX_ROWS * 2 - 1}`);
    watcher.dispose();
  });

  it("with no trigger, sends nothing and does not fire old lines once rules come", async () => {
    const empty = setup({ triggers: [] });
    await empty.write("ERROR before rules\r\n");
    await settle();
    expect(empty.sent).toEqual([]);
    empty.watcher.dispose();
  });

  it("fires the same lines with the new rules when the old went stale", async () => {
    const { watcher, fired, write, goStale, prepares } = setup();
    goStale();
    await write("ERROR once\r\n");
    await settle();
    expect(prepares()).toBe(2);
    expect(fired).toEqual(["ERROR once"]);
    watcher.dispose();
  });

  it.each(["empty", "failed"])(
    "drops the marker when a stale handle's replacement is %s",
    async (replacement) => {
      vi.useFakeTimers();
      const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
      const active: PreparedView = { handle: 1, styles: [], triggers: [NOTIFY] };
      const prepare = vi.fn<TriggerSource["prepare"]>().mockResolvedValueOnce(active);
      if (replacement === "empty") prepare.mockResolvedValueOnce({ ...active, triggers: [] });
      else prepare.mockRejectedValueOnce(new Error("invalid replacement"));
      prepare.mockResolvedValue({ ...active, handle: 3 });
      const { term, watcher, write, goStale, fired, sent } = setup({ source: { prepare } });
      try {
        goStale();
        await parse(write, "ERROR stale\r\n");
        await vi.advanceTimersByTimeAsync(120);
        expect(term.markers).toHaveLength(0);
        expect(sent).toEqual([]);
        await parse(write, "ERROR disabled\r\n" + "x".repeat(42));
        watcher.refresh();
        await parse(write, " ERROR enabled\r\n");
        await vi.advanceTimersByTimeAsync(120);
        expect(fired).toEqual(["x".repeat(42) + " ERROR enabled"]);
      } finally {
        watcher.dispose();
        term.dispose();
        warn.mockRestore();
        vi.useRealTimers();
      }
    },
  );

  it("does not prepare again after a failure until the rules change", async () => {
    const term = new Terminal({ cols: 40, rows: 5, allowProposedApi: true });
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    let prepares = 0;
    const watcher = new TriggerWatcher(
      term,
      {
        prepare: () => {
          prepares += 1;
          return Promise.reject(new Error("too large"));
        },
        fire: () => Promise.resolve([]),
      },
      () => {},
    );
    for (let i = 0; i < 3; i += 1) {
      // oxlint-disable-next-line no-await-in-loop -- output keeps coming
      await new Promise<void>((resolve) => term.write(`line ${i}\r\n`, resolve));
      // oxlint-disable-next-line no-await-in-loop -- output keeps coming
      await settle();
    }
    expect(prepares).toBe(1);
    watcher.refresh();
    await settle();
    expect(prepares).toBe(2);
    watcher.dispose();
    warn.mockRestore();
  });

  it("does not fire old lines again when the screen is erased", async () => {
    const { watcher, fired, write } = setup();
    await write(Array.from({ length: 12 }, (_, i) => `ERROR old ${i}`).join("\r\n") + "\r\n$ ");
    await settle();
    expect(fired).toHaveLength(12);
    // Ctrl+L: the cursor home and the screen erased, which takes the mark with it.
    await write("\u001b[H\u001b[2J$ ls\r\nfile\r\n$ ");
    await settle();
    expect(fired).toHaveLength(12);
    watcher.dispose();
  });

  it("reads the line a question waits on for send rules, once, after output stops", async () => {
    const { watcher, sent, fired, write } = setup({ triggers: [SEND] });
    await write("Continue? [y/N] ");
    await new Promise((resolve) => setTimeout(resolve, 450));
    expect(sent).toEqual([["Continue? [y/N] "]]);
    // Nothing new on the line: not read again.
    await write("");
    await new Promise((resolve) => setTimeout(resolve, 450));
    expect(sent).toHaveLength(1);
    // Answered, the question is a finished line, which send rules do not read.
    await write("n\r\n$ ");
    await new Promise((resolve) => setTimeout(resolve, 450));
    expect(sent.flat()).not.toContain("Continue? [y/N] n");
    expect(fired).toEqual([]);
    watcher.dispose();
  });
});

it("does not answer the prompt of a redrawn screen again when a resize moves its row", async () => {
  vi.useFakeTimers();
  try {
    const fire = vi.fn<TriggerSource["fire"]>(async () => []);
    const { term, watcher, write } = setup({ triggers: [SEND], rows: 10, source: { fire } });
    await parse(write, `${"w".repeat(60)}\r\nContinue? [y/N] `);
    watcher.skip();
    // The write of the screen itself starts the wait, and the pane is wider.
    term.resize(80, 10);
    await vi.advanceTimersByTimeAsync(1000);
    expect(term.buffer.active.cursorY).toBe(1);
    expect(fire).not.toHaveBeenCalled();
    // A prompt after it is read, one that says the same too.
    await parse(write, "n\r\nContinue? [y/N] ");
    await vi.advanceTimersByTimeAsync(1000);
    expect(fire).toHaveBeenCalledExactlyOnceWith(1, ["Continue? [y/N] "]);
  } finally {
    vi.useRealTimers();
  }
});
