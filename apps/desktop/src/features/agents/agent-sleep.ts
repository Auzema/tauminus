// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { canResume, resumeLostPane } from "@/app/agent-conversation.ts";
import type { Workbench } from "@/app/workbench.ts";
import { readAgentSleepMs } from "@/features/settings-dialog/readers.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import type { PaneId } from "@/features/workspace/layout.ts";

import { paneAgent } from "./pane-agent.ts";
import { sleepRefusal } from "./sleep-rule.ts";

/** When a pane's status last changed, as this window saw it. */
interface Seen {
  readonly signature: string;
  readonly since: number;
}

/**
 * Agent sleep (spec 10-R10, off by default): stops a finished, resumable
 * agent of this device that stayed off screen without interaction for the
 * chosen time, and resumes its conversation in the same place when its pane
 * comes on screen again. Reads the panes again on every change of the
 * layout, the window, the settings, the Agents list or an agent pane, and
 * keeps one timer for the earliest pane due. O(P) per check for P panes.
 */
export class AgentSleep {
  readonly #app: Workbench;
  readonly #seen = new Map<TerminalController, Seen>();
  readonly #watched = new Map<TerminalController, () => void>();
  readonly #resuming = new WeakSet<TerminalController>();
  readonly #stops: (() => void)[] = [];
  #timer: ReturnType<typeof setTimeout> | undefined;
  #queued = false;
  #disposed = false;

  constructor(app: Workbench) {
    this.#app = app;
  }

  /** Starts following the window. Call once the workspace exists. */
  watch(): void {
    const poke = () => this.#poke();
    const app = this.#app;
    this.#stops.push(
      app.workspace.subscribe(poke),
      app.subscribe(poke),
      app.settings.onAppChange(poke),
    );
    if (app.agentSessions) this.#stops.push(app.agentSessions.subscribe(poke));
    poke();
  }

  dispose(): void {
    this.#disposed = true;
    clearTimeout(this.#timer);
    for (const stop of this.#stops.splice(0)) stop();
    for (const stop of this.#watched.values()) stop();
    this.#watched.clear();
    this.#seen.clear();
  }

  /** Checks after the change that called it has finished. */
  #poke(): void {
    if (this.#queued || this.#disposed) return;
    this.#queued = true;
    queueMicrotask(() => {
      this.#queued = false;
      this.#check();
    });
  }

  #check(): void {
    if (this.#disposed) return;
    clearTimeout(this.#timer);
    this.#timer = undefined;
    const app = this.#app;
    const now = Date.now();
    const afterMs = readAgentSleepMs(app.settings.views);
    const live = new Set<TerminalController>();
    let due = Infinity;
    app.workspace.forEachTerminal((terminal, pane) => {
      live.add(terminal);
      const spec = terminal.spec;
      if (spec.kind === "plain-agent" && !this.#watched.has(terminal)) {
        this.#watched.set(
          terminal,
          terminal.subscribe(() => this.#poke()),
        );
      }
      if (terminal.sleeping) {
        if (terminal.watched && terminal.lostConversation) this.#resume(terminal, pane);
        return;
      }
      if (afterMs === undefined) {
        this.#seen.delete(terminal);
        return;
      }
      const row = paneAgent(app, pane);
      const status = terminal.getStatus().kind;
      const signature = [
        terminal.watched,
        status,
        row?.activity,
        row?.result,
        row?.resultSerial,
        row?.stale,
      ].join("|");
      const seen = this.#seen.get(terminal);
      const since = seen?.signature === signature ? seen.since : now;
      this.#seen.set(terminal, { signature, since });
      const quietSince = Math.max(since, terminal.lastInteractionAt);
      const refusal = sleepRefusal(
        {
          plainAgent: spec.kind === "plain-agent",
          running: status === "running",
          resumable:
            spec.kind === "plain-agent" &&
            spec.conversation !== undefined &&
            spec.conversation.hostId === spec.hostId &&
            canResume(spec.conversation),
          visible: terminal.watched,
          controlledElsewhere: terminal.getDesktopControl()?.local === false,
          asking: terminal.getPrompt() !== undefined || terminal.getPasteRequest() !== undefined,
          row,
          quietMs: now - quietSince,
        },
        afterMs,
      );
      if (refusal === undefined) {
        void terminal.sleep().then(() => this.#poke());
      } else if (refusal === "recent") {
        due = Math.min(due, quietSince + afterMs);
      }
    });
    for (const [terminal, stop] of this.#watched) {
      if (live.has(terminal)) continue;
      stop();
      this.#watched.delete(terminal);
    }
    for (const terminal of this.#seen.keys()) {
      if (!live.has(terminal)) this.#seen.delete(terminal);
    }
    if (due !== Infinity) {
      this.#timer = setTimeout(() => this.#check(), Math.max(0, due - now));
    }
  }

  /** Opening the pane resumes its conversation in the same place, once. */
  #resume(terminal: TerminalController, pane: PaneId): void {
    if (this.#resuming.has(terminal)) return;
    this.#resuming.add(terminal);
    // Not during the layout notification that showed the pane.
    queueMicrotask(() => {
      if (!this.#disposed && this.#app.workspace.terminal(pane) === terminal) {
        resumeLostPane(this.#app, pane);
      }
    });
  }
}
