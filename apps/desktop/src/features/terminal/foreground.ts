// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ForegroundAgentView, ForegroundView } from "@/ipc/sessions.ts";

/** The display name for each badge identifier returned by the local PTY. */
const AGENT_NAMES: Record<ForegroundAgentView, string> = {
  "claude-code": "Claude Code",
  codex: "Codex",
  opencode: "OpenCode",
  "gemini-cli": "Gemini CLI",
  hermes: "Hermes",
  omp: "oh-my-pi",
  pi: "Pi",
  cursor: "Cursor",
};

/**
 * The display name of a badge identifier, or of a catalog id the observer
 * reports when it is one of them; `undefined` for any other.
 */
export function agentName(id: string): string | undefined {
  return isForegroundAgent(id) ? AGENT_NAMES[id] : undefined;
}

function isForegroundAgent(id: string): id is ForegroundAgentView {
  return Object.hasOwn(AGENT_NAMES, id);
}

/** Reads soon after Enter, so a CLI that just started is in the process list. */
export const FIRST_LOOK_MS = 800;
/** Reads again while something runs, so the mark goes once the CLI exits. */
export const RUNNING_LOOK_MS = 3000;

interface Timers {
  set(run: () => void, ms: number): ReturnType<typeof setTimeout>;
  clear(handle: ReturnType<typeof setTimeout>): void;
}

const browserTimers: Timers = {
  set: (run, ms) => setTimeout(run, ms),
  clear: (handle) => clearTimeout(handle),
};

/**
 * Which agent CLI a plain local shell runs in front of it, such as `claude`
 * typed at its prompt, so its tab shows that CLI's mark. Reads only after
 * the user presses Enter, and then while anything runs: an idle shell costs
 * nothing.
 */
export class ForegroundWatch {
  #agent: string | undefined;
  #timer: ReturnType<typeof setTimeout> | undefined;
  #disposed = false;
  #reading = false;

  readonly #read: () => Promise<ForegroundView>;
  readonly #changed: () => void;
  readonly #timers: Timers;

  constructor(
    read: () => Promise<ForegroundView>,
    changed: () => void,
    timers: Timers = browserTimers,
  ) {
    this.#read = read;
    this.#changed = changed;
    this.#timers = timers;
  }

  /** The agent CLI the shell runs now; `undefined` for none. */
  get agent(): string | undefined {
    return this.#agent;
  }

  /** The user sent a line: look shortly after. */
  poke(): void {
    if (this.#disposed) return;
    this.#schedule(FIRST_LOOK_MS);
  }

  /** The session ended or was replaced: forget what ran in it. */
  reset(): void {
    this.#cancel();
    this.#set(undefined);
  }

  dispose(): void {
    this.#disposed = true;
    this.#cancel();
  }

  #schedule(ms: number): void {
    this.#cancel();
    this.#timer = this.#timers.set(() => {
      this.#timer = undefined;
      void this.#look();
    }, ms);
  }

  #cancel(): void {
    if (this.#timer !== undefined) this.#timers.clear(this.#timer);
    this.#timer = undefined;
  }

  async #look(): Promise<void> {
    if (this.#disposed) return;
    // One read at a time; a look that comes during one waits its turn.
    if (this.#reading) {
      this.#schedule(FIRST_LOOK_MS);
      return;
    }
    this.#reading = true;
    let state: ForegroundView | undefined;
    try {
      state = await this.#read();
    } catch {
      // A session that ended may no longer have a foreground probe.
    } finally {
      this.#reading = false;
    }
    if (this.#disposed) return;
    this.#set(state?.agent ? AGENT_NAMES[state.agent] : undefined);
    // A poke while reading scheduled its own look; else keep watching what runs.
    if (state?.running && this.#timer === undefined) this.#schedule(RUNNING_LOOK_MS);
  }

  #set(agent: string | undefined): void {
    if (agent === this.#agent) return;
    this.#agent = agent;
    this.#changed();
  }
}
