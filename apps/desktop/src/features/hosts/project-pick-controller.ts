// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Runs the reducer of project-pick.ts for the project dialog. It owns the
// state, applies each event at once (so a reply always meets the state the
// user's latest action made), and performs the backend calls the reducer
// asks for, returning each answer as a `reply` event with its token. React
// only subscribes to the state and dispatches events.

import type { CheckFor } from "@/ipc/index.ts";

import { CHECK_DELAY_MS } from "./project-dialog.ts";
import {
  type Effect,
  type PickEvent,
  type PickState,
  type Step,
  type Token,
  isCurrent,
  reducePick,
} from "./project-pick.ts";
import type { ProjectsStore } from "./projects-store.ts";

export class PickController {
  #state: PickState;
  readonly #initial: Step;
  readonly #listeners = new Set<() => void>();
  #timer: ReturnType<typeof setTimeout> | undefined;
  #running = false;
  /** Lists the folder of a navigation; set by the browser, which owns the listing. */
  #listHandler: ((token: Token) => void) | undefined;

  /** Sets how a navigation's folder is listed. */
  readonly onList = (handler: (token: Token) => void): void => {
    this.#listHandler = handler;
  };

  readonly #store: ProjectsStore;
  readonly #changingId: string | undefined;
  readonly #checks: (host: string | null) => boolean;
  readonly #describe: (failure: unknown) => string;

  constructor(
    store: ProjectsStore,
    changingId: string | undefined,
    initial: Step,
    /** Whether a host has folders to check: a Telnet host has none. */
    checks: (host: string | null) => boolean,
    describe: (failure: unknown) => string,
  ) {
    this.#store = store;
    this.#changingId = changingId;
    this.#initial = initial;
    this.#checks = checks;
    this.#describe = describe;
    this.#state = initial.state;
  }

  readonly subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  readonly snapshot = (): PickState => this.#state;

  /** Begins to answer replies, and asks what the first state is waiting for. */
  start(): void {
    this.#running = true;
    if (!this.#state.alive) this.#state = this.#initial.state;
    if (this.#state === this.#initial.state) {
      for (const effect of this.#initial.effects) this.#run(effect);
    }
  }

  /** The dialog is gone (or StrictMode is about to mount it again): no reply lands. */
  stop(): void {
    clearTimeout(this.#timer);
    this.#timer = undefined;
    this.#running = false;
    this.#state = { ...this.#state, alive: false };
  }

  readonly dispatch = (event: PickEvent): void => {
    if (!this.#running) return;
    const step = reducePick(this.#state, event);
    if (step.state !== this.#state) {
      this.#state = step.state;
      for (const listener of this.#listeners) listener();
    }
    for (const effect of step.effects) this.#run(effect);
  };

  #run(effect: Effect): void {
    if (effect.kind === "list") {
      this.#listHandler?.(effect.token);
      return;
    }
    const { token } = effect;
    const ask = () => {
      this.#timer = undefined;
      const now = this.#state;
      // An answer to this would be ignored: do not ask.
      if (!isCurrent(now, token)) return;
      if (!this.#checks(now.host)) return;
      // The debounce ran out and the check is sent: that is when it is stamped.
      if (token.source === "field") this.dispatch({ kind: "fire", token });
      const target: CheckFor =
        this.#changingId === undefined
          ? { kind: "host", host: now.host }
          : { kind: "project", id: this.#changingId };
      this.#store.checkPath(target, token.path).then(
        (view) => this.dispatch({ kind: "reply", token, result: { view } }),
        (failure: unknown) =>
          this.dispatch({ kind: "reply", token, result: { failed: this.#describe(failure) } }),
      );
    };
    if (effect.debounce) {
      clearTimeout(this.#timer);
      this.#timer = setTimeout(ask, CHECK_DELAY_MS);
    } else {
      ask();
    }
  }
}
