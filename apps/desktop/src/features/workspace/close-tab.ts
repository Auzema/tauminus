// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What closing a tab does to what runs in it, so the close dialog can say
// so before anything ends (spec 7.1: close tab, detach and end process are
// separate actions).

import type { SessionSpec } from "@/ipc/index.ts";

/** One pane as the close question sees it. */
export interface ClosingPane {
  readonly spec: SessionSpec | undefined;
  /** Whether a session runs or is starting in it. */
  readonly live: boolean;
}

/** What closing a tab would do. */
export interface CloseImpact {
  /** Some pane runs something the close ends or detaches: ask first. */
  readonly ask: boolean;
  /** Some pane's process ends: the confirm button is End process, a danger. */
  readonly ends: boolean;
  /** One sentence per kind of live pane, in pane order, each once. */
  readonly lines: readonly string[];
}

/** What closing does to one live pane, and whether its process ends. O(1). */
function effectOf(spec: SessionSpec | undefined): { line: string; ends: boolean } | undefined {
  switch (spec?.kind) {
    case undefined:
    case "local":
      return { line: "This is a local shell. Closing the tab ends its process.", ends: true };
    case "ssh":
    case "host":
      return {
        line: "This is a plain SSH session. Closing ends the remote process.",
        ends: true,
      };
    case "mosh":
      return { line: "This is a Mosh session. Closing ends the remote process.", ends: true };
    case "telnet":
      return {
        line: "This is a Telnet session. Closing ends what runs on the device.",
        ends: true,
      };
    case "serial":
      return { line: "This is a serial port. Closing the tab closes the port.", ends: true };
    case "tmux":
      return {
        line: "This tab shows a tmux session. Closing the tab detaches it; the session keeps running.",
        ends: false,
      };
    case "unavailable":
    default:
      return undefined;
  }
}

/**
 * What closing a tab with `panes` does. A tab whose sessions all ended or
 * never opened closes without a question. O(p) for p panes.
 */
export function closeImpact(panes: readonly ClosingPane[]): CloseImpact {
  const lines: string[] = [];
  let ends = false;
  for (const pane of panes) {
    const effect = pane.live ? effectOf(pane.spec) : undefined;
    if (!effect) continue;
    ends ||= effect.ends;
    if (!lines.includes(effect.line)) lines.push(effect.line);
  }
  return { ask: lines.length > 0, ends, lines };
}
