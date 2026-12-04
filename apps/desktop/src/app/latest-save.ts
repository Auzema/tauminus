// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Saves one value at a time, such as a panel's width for this device. A
 * value that arrives during a write waits, and a newer one replaces it, so at
 * most one write runs and at most one waits. After a write fails, `unsaved`
 * stays true until a later write succeeds, so the caller writes the same
 * value again instead of taking what it shows for what is stored. O(1) per
 * save.
 */
export class LatestSave<T> {
  readonly #write: (value: T) => Promise<void>;
  readonly #failed: (error: unknown) => void;
  #running = false;
  #waiting: { value: T; done: ((saved: boolean) => void)[] } | undefined;
  #unsaved = false;

  /** `write` stores a value; `failed` hears each write that failed. */
  constructor(write: (value: T) => Promise<void>, failed: (error: unknown) => void) {
    this.#write = write;
    this.#failed = failed;
  }

  /** Whether the last write failed and no write has succeeded since. */
  get unsaved(): boolean {
    return this.#unsaved;
  }

  /**
   * Writes `value`, or queues it behind the running write. Resolves true once
   * the write that carries it, `value` or a newer one that replaced it,
   * succeeded, and false when that write failed.
   */
  save(value: T): Promise<boolean> {
    return new Promise((done) => {
      if (this.#running) {
        this.#waiting = { value, done: [...(this.#waiting?.done ?? []), done] };
        return;
      }
      this.#run(value, [done]);
    });
  }

  #run(value: T, done: ((saved: boolean) => void)[]): void {
    this.#running = true;
    // The write starts now, and one that throws before it returns a promise
    // fails like one that rejects.
    const writing = (async () => {
      await this.#write(value);
    })();
    void writing.then(
      () => this.#finish(true, done),
      (error: unknown) => {
        this.#failed(error);
        this.#finish(false, done);
      },
    );
  }

  #finish(saved: boolean, done: ((saved: boolean) => void)[]): void {
    this.#running = false;
    const next = this.#waiting;
    this.#waiting = undefined;
    // A waiting value is newer than the one just written: its write decides.
    if (next) this.#run(next.value, next.done);
    else this.#unsaved = !saved;
    for (const resolve of done) resolve(saved);
  }
}
