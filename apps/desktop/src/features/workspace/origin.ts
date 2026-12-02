// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Where a tab's session runs, when the strip's project does not already say
// it: a tmux session, a serial port, or a connection to another machine. A
// shell of the project's own host has no origin mark.

import { formatEndpoint } from "@/features/ssh/destination.ts";
import type { SessionSpec } from "@/ipc/index.ts";

/** The shape of an origin mark. */
export type OriginKind = "tmux" | "serial" | "remote";

export interface TabOrigin {
  readonly kind: OriginKind;
  /** The mark's accessible name and tooltip. */
  readonly label: string;
}

/** The origin of one pane's session, or none for a plain shell. O(1). */
export function originOf(spec: SessionSpec | undefined): TabOrigin | undefined {
  switch (spec?.kind) {
    case "tmux":
      return { kind: "tmux", label: `tmux session on ${spec.label}` };
    case "serial":
      return { kind: "serial", label: `Serial port ${spec.port.path}` };
    case "ssh":
      return { kind: "remote", label: `SSH to ${formatEndpoint(spec.target.destination)}` };
    case "telnet":
      return { kind: "remote", label: `Telnet to ${spec.label}` };
    case "mosh":
      return { kind: "remote", label: `Mosh to ${spec.label}` };
    case undefined:
    case "local":
    case "host":
    case "unavailable":
    default:
      return undefined;
  }
}

/** The origin of a tab: that of its first pane that has one. O(p) for p panes. */
export function tabOriginOf(specs: readonly (SessionSpec | undefined)[]): TabOrigin | undefined {
  for (const spec of specs) {
    const origin = originOf(spec);
    if (origin) return origin;
  }
  return undefined;
}
