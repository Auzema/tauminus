// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { TransferView } from "@/ipc/index.ts";

export function transferHostNames(hosts: readonly { id: string; label: string }[]) {
  const byLabel = new Map<string, string[]>();
  const names = new Map<string, string>();
  for (const { id, label } of hosts) {
    const group = byLabel.get(label);
    if (group) group.push(id);
    else byLabel.set(label, [id]);
    names.set(id, label);
  }
  // A user's literal label may also equal a disambiguated label. Follow
  // those collisions until each displayed destination has its own name.
  const pending: string[] = [];
  for (const [label, ids] of byLabel) {
    if (ids.length > 1 || label === "This computer" || label.startsWith("Saved host [")) {
      pending.push(label);
    }
  }
  while (pending.length) {
    const label = pending.pop()!;
    const ids = byLabel.get(label);
    if (!ids) continue;
    byLabel.delete(label);
    for (const id of ids) {
      const display = label + " [" + encodeURIComponent(id) + "]";
      names.set(id, display);
      if (byLabel.has(display)) pending.push(display);
    }
  }
  return names;
}

export function transferHostName(hosts: ReadonlyMap<string, string>, id: string): string {
  if (!id) return "This computer";
  return hosts.get(id) ?? "Saved host [" + encodeURIComponent(id) + "]";
}

/** `1.2 MB`, in powers of 1000 as file managers show them. */
export function sizeText(bytes: number): string {
  if (bytes < 1000) return `${bytes} B`;
  const units = ["kB", "MB", "GB", "TB"];
  let value = bytes / 1000;
  let unit = 0;
  // The unit follows the rounded figure: 999,999 bytes is 1.0 MB, not 1000 kB.
  while (Number(rounded(value)) >= 1000 && unit < units.length - 1) {
    value /= 1000;
    unit += 1;
  }
  return `${rounded(value)} ${units[unit]}`;
}

/** One decimal below 10 (`9.5`), whole numbers from there (`10`, not `10.0`). */
function rounded(value: number): string {
  const tenths = value.toFixed(1);
  return Number(tenths) < 10 ? tenths : value.toFixed(0);
}

/** `45 s`, `3 min 5 s`, `2 h 4 min`: the two largest units. */
export function durationText(seconds: number): string {
  const total = Math.max(0, Math.round(seconds));
  if (total < 60) return `${total} s`;
  if (total < 3600) {
    const rest = total % 60;
    return rest === 0 ? `${Math.floor(total / 60)} min` : `${Math.floor(total / 60)} min ${rest} s`;
  }
  const minutes = Math.floor((total % 3600) / 60);
  return minutes === 0
    ? `${Math.floor(total / 3600)} h`
    : `${Math.floor(total / 3600)} h ${minutes} min`;
}

export type TransferKind = TransferView["status"]["kind"];

/** The queue's states that still have work: they hold a place or a slot. */
export function isActive(kind: TransferKind): boolean {
  return kind === "queued" || kind === "transferring";
}

export function isFinished(kind: TransferKind): boolean {
  return kind === "completed" || kind === "failed" || kind === "cancelled" || kind === "skipped";
}

export type TransferAction = "pause" | "resume" | "retry" | "cancel";

/** What the user may do to an item in each state (spec 13.2-R2, 13.2-R3). */
export function actionsFor(
  view: Pick<TransferView, "status" | "stopping" | "resume">,
): TransferAction[] {
  if (view.stopping) return [];
  if (view.resume?.kind === "chooseFile") return ["cancel"];
  switch (view.status.kind) {
    case "queued":
    case "transferring":
      return ["pause", "cancel"];
    case "paused":
      return ["resume", "cancel"];
    case "conflict":
      return ["cancel"];
    case "failed":
      return ["retry", "cancel"];
    default:
      return [];
  }
}

/**
 * Whole percent of an unfinished transfer's `done` in `total`, rounded down
 * and held at 99%: a copy can still fail after its last byte, while the
 * source is checked and the destination published. Only the completed state
 * says the transfer is done.
 */
function shareText(done: number, total: number): string {
  return `${Math.min(99, Math.floor((100 * done) / total))}%`;
}

/** Active, queued and paused jobs contribute their actual bytes to the summary. */
export function queueSummary(rows: readonly TransferView[]) {
  const pending = rows.filter(
    (row) =>
      isActive(row.status.kind) || row.status.kind === "paused" || row.status.kind === "conflict",
  );
  const failed = rows.filter((row) => row.status.kind === "failed").length;
  if (!pending.length) return { count: 0, failed, text: "No running transfers" };
  const active = pending.filter((row) => row.status.kind === "transferring");
  const total = pending.reduce((n, row) => n + (row.total ?? 0), 0);
  const done = pending.reduce((n, row) => n + (row.done ?? 0), 0);
  const percent =
    total > 0 && pending.every((row) => row.total !== null)
      ? shareText(done, total)
      : "Progress unknown";
  const rate = active.length
    ? active.every((row) => row.speed !== null)
      ? sizeText(active.reduce((n, row) => n + (row.speed ?? 0), 0)) + "/s"
      : "Measuring rate"
    : pending.every((row) => row.status.kind === "paused")
      ? "paused"
      : "queued";
  const count = pending.length;
  return { count, failed, text: `${count} transfer${count === 1 ? "" : "s"}, ${percent}, ${rate}` };
}

export function transferDestination(row: TransferView) {
  const local = row.direction === "download" || (row.direction === "copy" && row.session === 0);
  const host = local ? "" : (row.hosts[0] ?? "");
  const prefix = host + ":";
  const path =
    host && row.direction === "copy" && row.destination.startsWith(prefix)
      ? row.destination.slice(prefix.length)
      : row.destination;
  return { host, path };
}

function resumeText(view: Pick<TransferView, "resume">): string {
  const resume = view.resume;
  if (resume === null) return "";
  if (resume.kind === "chooseFile") return "choose the file again in Upload file for agent";
  if (resume.kind === "again") return "will transfer again";
  return `resumes from ${sizeText(resume.offset ?? 0)}`;
}

/** The result column of a row: state, cause, progress, speed and time left. */
export function statusText(view: TransferView): string {
  const text = stateText(view);
  return view.leftover === null ? text : `${text}. ${view.leftover}`;
}

function stateText(view: TransferView): string {
  switch (view.status.kind) {
    case "queued":
      return "Queued";
    case "transferring": {
      if (view.stopping) return "Stopping";
      if (view.note !== null) return view.note;
      const parts = [
        view.total && view.done !== null ? shareText(view.done, view.total) : "Transferring",
      ];
      if ((view.resumedFrom ?? 0) > 0) parts.push(`resumed at ${sizeText(view.resumedFrom ?? 0)}`);
      if (view.speed !== null) parts.push(`${sizeText(view.speed)}/s`);
      if (view.secondsLeft !== null) parts.push(`${durationText(view.secondsLeft)} left`);
      return parts.join(", ");
    }
    case "paused": {
      const note = resumeText(view);
      return note === "" ? "Paused" : `Paused, ${note}`;
    }
    case "failed": {
      const note = resumeText(view);
      const reason = view.status.reason === "" ? "Failed" : `Failed: ${view.status.reason}`;
      return note === "" ? reason : `${reason}, ${note}`;
    }
    case "completed": {
      const result = view.publicationPending ? "Folder not published yet" : "Completed";
      return view.note ? `${result}. ${view.note}` : result;
    }
    case "conflict":
      return `Waiting for a choice: ${view.status.reason}`;
    case "skipped":
      return "Skipped";
    default:
      return "Cancelled";
  }
}
