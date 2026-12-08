// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  AsksInput,
  Cancelled,
  CheckCircle,
  Failed,
  Interrupted,
  NoResult,
  Starting,
  Unknown,
  Unconfirmed,
  Working,
} from "@/design/icons.tsx";
import { type ListedAgent, type StatusWord, statusLabel, statusWord } from "./agents-list.ts";

/** The status icon: its own shape per status, with an accessible name and tooltip (9.2-R5). */
const STATUS_ICON: Record<StatusWord, (props: { className?: string }) => React.JSX.Element> = {
  "Needs input": AsksInput,
  Failed: Failed,
  Interrupted: Interrupted,
  Starting: Starting,
  Working: Working,
  "Cancelling…": Working,
  Completed: CheckCircle,
  Cancelled: Cancelled,
  "No result": NoResult,
  Unconfirmed: Unconfirmed,
  Unknown: Unknown,
};

export type AgentStatus =
  | { readonly kind: "row"; readonly row: ListedAgent }
  | { readonly kind: "placeholder"; readonly word: "Starting" | "Unknown" };

export function AgentStatusIcon({ status, id }: { status: AgentStatus; id?: string | undefined }) {
  const row = status.kind === "row" ? status.row : undefined;
  const word = status.kind === "row" ? statusWord(status.row) : status.word;
  const description = row ? statusLabel(row) : word;
  const label = row?.stale ? `${description} (last known)` : description;
  const Icon = STATUS_ICON[word];
  const colour =
    word === "Needs input"
      ? "text-status-attention"
      : word === "Failed"
        ? "text-danger"
        : "text-muted";
  return (
    <span
      id={id}
      // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- the span names an inline SVG
      role="img"
      aria-label={label}
      data-tip={label}
      className="inline-flex shrink-0 items-center gap-1"
    >
      <Icon className={`size-3 ${colour}`} aria-hidden />
      <span
        aria-hidden="true"
        className={row?.cancelling ? "text-muted" : "hidden text-muted any-pointer-coarse:inline"}
      >
        {row && row.result !== null && row.activity !== "idle" ? description : word}
      </span>
    </span>
  );
}
