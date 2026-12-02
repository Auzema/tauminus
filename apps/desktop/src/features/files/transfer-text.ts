// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { TransferView } from "@/ipc/index.ts";

/** `1.2 MB`, in powers of 1000 as file managers show them. */
export function sizeText(bytes: number): string {
  if (bytes < 1000) return `${bytes} B`;
  const units = ["kB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = "B";
  for (const next of units) {
    if (value < 1000) break;
    value /= 1000;
    unit = next;
  }
  return `${value.toFixed(value < 10 ? 1 : 0)} ${unit}`;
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
  return kind === "completed" || kind === "failed" || kind === "cancelled";
}

export type TransferAction = "pause" | "resume" | "retry" | "cancel";

/** What the user may do to an item in each state (spec 13.2-R2, 13.2-R3). */
export function actionsFor(view: Pick<TransferView, "status" | "stopping">): TransferAction[] {
  if (view.stopping) return [];
  switch (view.status.kind) {
    case "queued":
    case "transferring":
      return ["pause", "cancel"];
    case "paused":
      return ["resume", "cancel"];
    case "failed":
      return ["retry", "cancel"];
    default:
      return [];
  }
}

function resumeText(view: Pick<TransferView, "resume">): string {
  const resume = view.resume;
  if (resume === null) return "";
  if (resume.kind === "again") return "will transfer again";
  return `resumes from ${sizeText(resume.offset ?? 0)}`;
}

/** The result column of a row: state, cause, progress, speed and time left. */
export function statusText(view: TransferView): string {
  const text = stateText(view);
  return view.leftover === null ? text : `${text}. ${view.leftover}`;
}

function stateText(view: TransferView): string {
  const done = view.done ?? 0;
  const total = view.total ?? 0;
  const share = total > 0 ? Math.round((done / total) * 100) : 100;
  switch (view.status.kind) {
    case "queued":
      return "Queued";
    case "transferring": {
      if (view.stopping) return "Stopping";
      if (view.note !== null) return view.note;
      const parts = [`${share}%`];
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
    case "completed":
      return "Completed";
    default:
      return "Cancelled";
  }
}
