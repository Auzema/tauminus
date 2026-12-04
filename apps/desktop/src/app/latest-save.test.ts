// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { LatestSave } from "./latest-save.ts";

/** A store whose writes wait until the test answers them, in order. */
function heldStore() {
  const waiting: { value: number; answer: (ok: boolean) => void }[] = [];
  const stored: number[] = [];
  const errors: unknown[] = [];
  const save = new LatestSave<number>(
    (value) =>
      new Promise((resolve, reject) => {
        waiting.push({
          value,
          answer: (ok) => {
            if (!ok) return reject(new Error("disk full"));
            stored.push(value);
            resolve();
          },
        });
      }),
    (error) => errors.push(error),
  );
  return {
    save,
    stored,
    errors,
    /** Answers the oldest waiting write and lets its callbacks run. */
    async answer(ok: boolean) {
      waiting.shift()?.answer(ok);
      await new Promise((r) => setTimeout(r, 0));
    },
    get pending() {
      return waiting.map((write) => write.value);
    },
  };
}

describe("LatestSave", () => {
  it("writes one value at a time, and a newer waiting value replaces an older one", async () => {
    const store = heldStore();
    const first = store.save.save(1);
    const second = store.save.save(2);
    const third = store.save.save(3);
    expect(store.pending).toEqual([1]);
    await store.answer(true);
    expect(store.pending).toEqual([3]);
    await store.answer(true);
    expect(store.stored).toEqual([1, 3]);
    // The replaced value is saved by the write that carried the newer one.
    await expect(Promise.all([first, second, third])).resolves.toEqual([true, true, true]);
    expect(store.save.unsaved).toBe(false);
  });

  it("resolves false and stays unsaved after a failed write, until a later write succeeds", async () => {
    const store = heldStore();
    const failed = store.save.save(5);
    await store.answer(false);
    await expect(failed).resolves.toBe(false);
    expect(store.errors).toHaveLength(1);
    expect(store.save.unsaved).toBe(true);
    const retried = store.save.save(5);
    await store.answer(true);
    await expect(retried).resolves.toBe(true);
    expect(store.stored).toEqual([5]);
    expect(store.save.unsaved).toBe(false);
  });

  it("lets the newer waiting write decide, whatever the one before it did", async () => {
    const store = heldStore();
    void store.save.save(1);
    const newer = store.save.save(2);
    await store.answer(false);
    // The failed write was older than the waiting one, which now runs.
    expect(store.pending).toEqual([2]);
    await store.answer(true);
    await expect(newer).resolves.toBe(true);
    expect(store.save.unsaved).toBe(false);
    void store.save.save(3);
    const last = store.save.save(4);
    await store.answer(true);
    await store.answer(false);
    await expect(last).resolves.toBe(false);
    expect(store.save.unsaved).toBe(true);
  });

  it("fails a write that throws before it returns a promise like one that rejects", async () => {
    const errors: unknown[] = [];
    const save = new LatestSave<number>(
      () => {
        throw new Error("no store");
      },
      (error) => errors.push(error),
    );
    await expect(save.save(1)).resolves.toBe(false);
    expect(errors).toHaveLength(1);
    expect(save.unsaved).toBe(true);
  });
});
