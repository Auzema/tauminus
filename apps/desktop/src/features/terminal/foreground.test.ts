// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ForegroundView } from "@/ipc/sessions.ts";
import { FIRST_LOOK_MS, ForegroundWatch, RUNNING_LOOK_MS } from "./foreground.ts";

describe("ForegroundWatch", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("shows no badge for a retired CLI reported by an older backend", async () => {
    const watch = new ForegroundWatch(
      async () => ({ running: true, agent: "gemini-cli" }),
      () => {},
    );
    watch.poke();
    await vi.advanceTimersByTimeAsync(FIRST_LOOK_MS);
    expect(watch.agent).toBeUndefined();
    watch.dispose();
  });

  it("reads only after Enter, then while something runs, and drops the mark when it exits", async () => {
    let state: ForegroundView = { running: false, agent: null };
    const read = vi.fn<() => Promise<ForegroundView>>(() => Promise.resolve(state));
    const changed = vi.fn<() => void>();
    const watch = new ForegroundWatch(read, changed);
    // An idle shell is never read.
    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS * 3);
    expect(read).not.toHaveBeenCalled();

    state = { running: true, agent: null };
    watch.poke();
    await vi.advanceTimersByTimeAsync(FIRST_LOOK_MS);
    expect(read).toHaveBeenCalledTimes(1);
    expect(watch.agent).toBeUndefined();
    expect(changed).not.toHaveBeenCalled();

    state = { running: true, agent: "claude-code" };
    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS);
    expect(watch.agent).toBe("Claude Code");
    expect(changed).toHaveBeenCalledTimes(1);

    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS);
    expect(read).toHaveBeenCalledTimes(3);
    expect(changed).toHaveBeenCalledTimes(1);

    state = { running: false, agent: null };
    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS);
    expect(watch.agent).toBeUndefined();
    expect(changed).toHaveBeenCalledTimes(2);
    // Nothing runs: the watch stops reading.
    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS * 3);
    expect(read).toHaveBeenCalledTimes(4);
  });

  it("treats a failed read as nothing running, and stops after reset or dispose", async () => {
    const read = vi.fn<() => Promise<ForegroundView>>().mockRejectedValue(new Error("ended"));
    const watch = new ForegroundWatch(read, () => {});
    watch.poke();
    await vi.advanceTimersByTimeAsync(FIRST_LOOK_MS);
    expect(watch.agent).toBeUndefined();

    read.mockResolvedValue({ running: true, agent: "codex" });
    watch.poke();
    await vi.advanceTimersByTimeAsync(FIRST_LOOK_MS);
    expect(watch.agent).toBe("Codex");
    watch.reset();
    expect(watch.agent).toBeUndefined();
    watch.poke();
    watch.dispose();
    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS * 2);
    expect(read).toHaveBeenCalledTimes(2);
  });
});
