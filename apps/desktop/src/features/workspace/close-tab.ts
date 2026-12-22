// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What closing a tab does to what runs in it, so the close dialog can say
// so before anything ends (spec 7.1).

import type { SessionSpec } from "@/ipc/index.ts";

/** One pane as the close question sees it. */
export interface ClosingPane {
  readonly spec: SessionSpec | undefined;
  /** Whether a session runs or starts in it. */
  readonly live: boolean;
  /** A lost pane can still have screen contents worth keeping. */
  readonly cached?: boolean;
}

/** What the question closes: a whole tab, or one pane of it. */
type Closing = "tab" | "pane";

/**
 * Whether a pane in `status` still holds a session the close would end. O(1).
 */
export function isLive(status: string | undefined): boolean {
  return status !== undefined && status !== "exited" && status !== "failed" && status !== "cached";
}

/** What closing a tab would do. */
export interface CloseImpact {
  /** Some pane runs something the close ends: ask first. */
  readonly ask: boolean;
  /** Some pane's process ends when the tab or pane closes. */
  readonly ends: boolean;
  /**
   * Some pane holds a serial port the close lets go of, and no process
   * ends: the confirm button is Close port, a danger.
   */
  readonly closesPort: boolean;
  /** One sentence per kind of live pane, in pane order, each once. */
  readonly lines: readonly string[];
}

interface PaneEffect {
  readonly line: string;
  readonly ends: boolean;
  readonly closesPort?: true;
}

/** What closing does to one live pane, and whether its process ends. O(1). */
function effectOf(pane: ClosingPane, what: Closing): PaneEffect | undefined {
  if (pane.cached) {
    return { line: `Closing this ${what} discards its cached terminal screen.`, ends: false };
  }
  if (!pane.live) return undefined;
  switch (pane.spec?.kind) {
    case undefined:
    case "local":
      return { line: `This is a local shell. Closing the ${what} ends its process.`, ends: true };
    case "host":
      return { line: "This is a plain SSH session. Closing ends the remote process.", ends: true };
    // A plain PTY keeps nothing on the host: the agent ends with its tab.
    case "plain-agent":
      return pane.spec.hostId === null
        ? {
            line: `This is an agent in a local terminal. Closing the ${what} ends its process.`,
            ends: true,
          }
        : { line: "This is an agent over plain SSH. Closing ends the remote process.", ends: true };
    case "mosh":
      return { line: "This is a Mosh session. Closing ends the remote process.", ends: true };
    case "telnet":
      return {
        line: "This is a Telnet session. Closing ends what runs on the device.",
        ends: true,
      };
    case "serial":
      return {
        line: `This is a serial port. Closing the ${what} closes the port.`,
        ends: false,
        closesPort: true,
      };
    case "unavailable":
    default:
      return undefined;
  }
}

/**
 * What closing a tab, or one pane with `what` set to "pane", does to
 * `panes`. Sessions that all ended or never opened close without a
 * question. O(p) for p panes.
 */
export function closeImpact(panes: readonly ClosingPane[], what: Closing = "tab"): CloseImpact {
  const lines = new Set<string>();
  let ends = false;
  let port = false;
  for (const pane of panes) {
    const effect = effectOf(pane, what);
    if (!effect) continue;
    ends ||= effect.ends;
    port ||= effect.closesPort === true;
    lines.add(effect.line);
  }
  return { ask: lines.size > 0, ends, closesPort: port && !ends, lines: [...lines] };
}
