// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  Cancelled,
  Check,
  Close,
  Dot,
  Interrupted,
  Minus,
  More,
  StatusRing,
  Working,
} from "@/design/icons.tsx";
import { Spinner } from "@/design/Button.tsx";
import {
  type ListedAgent,
  type StatusWord,
  groupOf,
  statusLabel,
  statusWord,
} from "./agents-list.ts";

/** The status icon: its own shape per status, with an accessible name and tooltip (9.2-R5). */
const STATUS_ICON: Record<StatusWord, React.JSX.Element> = {
  "Needs input": <Dot size={8} weight="fill" />,
  Failed: <Close size={12} weight="bold" />,
  Interrupted: <Interrupted size={12} weight="bold" />,
  Starting: <Working size={12} />,
  Working: <Spinner className="size-3 [&_svg]:size-3" />,
  "Cancelling…": <Cancelled size={12} />,
  Completed: <Check size={12} weight="bold" />,
  Cancelled: <Minus size={12} weight="bold" />,
  "No result": <StatusRing size={12} />,
  Unconfirmed: <More size={12} />,
  Unknown: <StatusRing size={12} dashed />,
};

export type AgentStatus =
  | { readonly kind: "row"; readonly row: ListedAgent }
  | { readonly kind: "placeholder"; readonly word: "Starting" | "Unknown" };

export function AgentStatusIcon({ status, id }: { status: AgentStatus; id?: string | undefined }) {
  const row = status.kind === "row" ? status.row : undefined;
  const word = status.kind === "row" ? statusWord(status.row) : status.word;
  const description = row ? statusLabel(row) : word;
  const label = row?.stale ? `${description} (last known)` : description;
  const group = row ? groupOf(row) : word === "Starting" ? "progress" : "unknown";
  return (
    <span
      id={id}
      // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- the span names an inline SVG
      role="img"
      aria-label={label}
      data-tip={label}
      style={{ color: `var(--tm-status-${group})` }}
      className="inline-flex shrink-0 items-center gap-1"
    >
      <span className="inline-flex size-3 items-center justify-center">{STATUS_ICON[word]}</span>
      <span
        aria-hidden="true"
        className={row?.cancelling ? "text-muted" : "hidden text-muted any-pointer-coarse:inline"}
      >
        {row && row.result !== null && row.activity !== "idle" ? description : word}
      </span>
    </span>
  );
}
