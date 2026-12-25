// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { LiveSessionView, PaneLaunchSpec, PaneTreeSpec, WorkspaceSpec } from "@/ipc/index.ts";

/** A session a kept pane shows again. `view` is missing when the list could not be read. */
interface ClaimedSession {
  readonly id: string;
  readonly view?: LiveSessionView;
}

/**
 * Whether its tab would close by itself, as after `exit` in a shell, or had
 * shown its end before it closed.
 */
function isOver({ end, seen, runsAgent }: LiveSessionView): boolean {
  return end !== null && (seen || (end.exitCode === 0 && !end.lost && !runsAgent));
}

/**
 * The sessions that run while a page has no pane for them, each given to
 * one pane at most: a second pane on the same session would take it from
 * the first.
 */
export class LiveSessions {
  readonly #waiting: Map<string, LiveSessionView>;
  readonly #taken = new Set<string>();
  /** The list could not be read: a pane asks for its session and hears whether it runs. */
  readonly #unknown: boolean;

  constructor(list: readonly LiveSessionView[] | undefined) {
    this.#unknown = list === undefined;
    this.#waiting = new Map((list ?? []).map((one) => [one.id, one]));
  }

  /** A pane shows `id` already. */
  forget(id: string): void {
    this.#taken.add(id);
    this.#waiting.delete(id);
  }

  /** The session `id` for the pane kept with it, if it runs and no other pane took it. */
  claim(id: string, launch: PaneLaunchSpec): ClaimedSession | undefined {
    if (this.#taken.has(id)) return undefined;
    const view = this.#waiting.get(id);
    // While nobody knows, every pane asks and keeps its id, but for an agent
    // known to have ended. One called ended while it may run would offer to
    // resume its conversation in another.
    const ended = launch.kind === "unavailable" && launch.reason === "plainAgentExited";
    if (!view && (!this.#unknown || ended)) return undefined;
    this.forget(id);
    return view ? { id, view } : { id };
  }

  /** The list could not be read. */
  get unknown(): boolean {
    return this.#unknown;
  }

  /**
   * Leaves the sessions that panes of `workspace` were kept with to whoever
   * opens it later. Returns how many of them go on. O(P).
   */
  leaveTo(workspace: WorkspaceSpec): number {
    let left = 0;
    const visit = (tree: PaneTreeSpec): void => {
      if (tree.kind !== "pane") return tree.children.forEach(visit);
      const view = tree.session == null ? undefined : this.#waiting.get(tree.session);
      if (!view) return;
      this.forget(view.id);
      if (!isOver(view)) left += 1;
    };
    for (const tab of workspace.tabs) visit(tab.tree);
    return left;
  }

  /** Those no pane took that have something to show. */
  unclaimed(): LiveSessionView[] {
    return [...this.#waiting.values()].filter((one) => !isOver(one));
  }

  /** Those no pane took that have nothing left to show. */
  over(): LiveSessionView[] {
    return [...this.#waiting.values()].filter(isOver);
  }
}
