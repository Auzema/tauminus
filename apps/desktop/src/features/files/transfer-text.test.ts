// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { TransferView } from "@/ipc/index.ts";

import {
  type TransferKind,
  actionsFor,
  durationText,
  isActive,
  isFinished,
  sizeText,
  queueSummary,
  transferDestination,
  transferHostNames,
  transferHostName,
  statusText,
} from "./transfer-text.ts";

function view(patch: Partial<TransferView> = {}): TransferView {
  return {
    id: 1,
    session: 1,
    direction: "download",
    name: "app.log",
    source: "/srv/app.log",
    destination: "/home/me/app.log",
    hosts: ["web"],
    done: 500,
    total: 1000,
    resumedFrom: 0,
    status: { kind: "transferring" },
    note: null,
    stopping: false,
    resume: null,
    speed: null,
    secondsLeft: null,
    leftover: null,
    publicationPending: false,
    cleaning: false,
    revision: 0,
    ...patch,
  };
}

describe("queueSummary", () => {
  it("weights unfinished bytes, sums measured rates, and counts failures separately", () => {
    expect(
      queueSummary([
        view({ total: 3000, done: 1000, speed: 2000 }),
        view({ total: 1000, done: 0, speed: 3000 }),
        view({ status: { kind: "failed", reason: "permission denied" } }),
      ]),
    ).toEqual({ count: 2, failed: 1, text: "2 transfers, 25%, 5.0 kB/s" });
    expect(queueSummary([view({ status: { kind: "completed" } })]).text).toBe(
      "No running transfers",
    );
    expect(queueSummary([view({ total: null })]).text).toContain("Progress unknown");
  });
  it("stays below 100% until the transfer completes", () => {
    const left = (done: number) => queueSummary([view({ total: 10_000_000_000, done })]).text;
    expect(left(9_960_000_000)).toBe("1 transfer, 99%, Measuring rate");
    expect(left(10_000_000_000)).toBe("1 transfer, 99%, Measuring rate");
    expect(queueSummary([view({ total: 100, done: 29 })]).text).toContain(", 29%,");
  });
  it("uses the transfer's destination host and preserves colons in paths", () => {
    expect(
      transferDestination(
        view({ direction: "copy", destination: "two:/logs/a:b", hosts: ["two", "one"] }),
      ),
    ).toEqual({ host: "two", path: "/logs/a:b" });
    expect(
      transferDestination(view({ session: 0, direction: "copy", hosts: ["source"] })).host,
    ).toBe("");
  });
});

describe("statusText", () => {
  it("names each of the six states", () => {
    expect(statusText(view({ status: { kind: "queued" } }))).toBe("Queued");
    expect(statusText(view())).toBe("50%");
    expect(statusText(view({ status: { kind: "paused" } }))).toBe("Paused");
    expect(statusText(view({ status: { kind: "completed" } }))).toBe("Completed");
    expect(statusText(view({ status: { kind: "cancelled" } }))).toBe("Cancelled");
    expect(statusText(view({ status: { kind: "failed", reason: "" } }))).toBe("Failed");
  });

  it("stays below 100% until the transfer completes", () => {
    expect(statusText(view({ total: 10_000_000_000, done: 9_960_000_000 }))).toBe("99%");
    expect(statusText(view({ total: 10_000_000_000, done: 9_999_999_999 }))).toBe("99%");
    expect(statusText(view({ total: 1000, done: 1000 }))).toBe("99%");
    expect(statusText(view({ total: 1000, done: 1000, status: { kind: "completed" } }))).toBe(
      "Completed",
    );
    expect(statusText(view({ total: 100, done: 29 }))).toBe("29%");
  });

  it("shows speed and time left only when the backend has them", () => {
    expect(statusText(view({ speed: null, secondsLeft: null }))).toBe("50%");
    expect(statusText(view({ speed: 2_500_000, secondsLeft: 125 }))).toBe(
      "50%, 2.5 MB/s, 2 min 5 s left",
    );
    expect(statusText(view({ resumedFrom: 400, speed: 100 }))).toBe(
      "50%, resumed at 400 B, 100 B/s",
    );
  });

  it("says where a paused item resumes or that it must transfer again", () => {
    const paused = { status: { kind: "paused" } } as const;
    expect(statusText(view({ ...paused, resume: { kind: "from", offset: 412_000_000 } }))).toBe(
      "Paused, resumes from 412 MB",
    );
    expect(statusText(view({ ...paused, resume: { kind: "again" } }))).toBe(
      "Paused, will transfer again",
    );
  });

  it("gives the cause of a failure and what a retry does", () => {
    const failed = { status: { kind: "failed", reason: "no space left" } } as const;
    expect(statusText(view({ ...failed, resume: { kind: "again" } }))).toBe(
      "Failed: no space left, will transfer again",
    );
    expect(statusText(view({ ...failed, resume: { kind: "from", offset: 2000 } }))).toBe(
      "Failed: no space left, resumes from 2.0 kB",
    );
  });

  it("shows the published replacement's recovery path and offers no retry", () => {
    const note =
      "Replacement reached /out/report. Saved original: /out/.tauminus-replace-123/original/report";
    const published = view({ status: { kind: "completed" }, note });
    expect(statusText(published)).toBe(`Completed. ${note}`);
    expect(actionsFor(published)).not.toContain("retry");
    const failed = view({ status: { kind: "failed", reason: "Could not restore the original" } });
    expect(statusText(failed)).toBe("Failed: Could not restore the original");
    expect(actionsFor(failed)).toContain("retry");
  });

  it("says what a waiting transfer waits for, and that a stop is on its way", () => {
    expect(statusText(view({ note: "Waiting for the connection, retry in 5 s" }))).toBe(
      "Waiting for the connection, retry in 5 s",
    );
    expect(statusText(view({ stopping: true }))).toBe("Stopping");
  });

  it("says when the part file of a cancelled item could not be removed", () => {
    const left =
      "The part file was left on the host; it is removed or resumed the next time this file is transferred";
    expect(statusText(view({ status: { kind: "cancelled" }, leftover: left }))).toBe(
      `Cancelled. ${left}`,
    );
    expect(statusText(view({ status: { kind: "cancelled" } }))).toBe("Cancelled");
  });

  it("never uses a middle dot connector or an em dash", () => {
    const all = [
      view({ speed: 10, secondsLeft: 5, resumedFrom: 4 }),
      view({ status: { kind: "failed", reason: "x" }, resume: { kind: "again" } }),
      view({ status: { kind: "paused" }, resume: { kind: "from", offset: 1 } }),
    ].map(statusText);
    for (const text of all) {
      expect(text).not.toContain(" · ");
      expect(text).not.toContain("—");
    }
  });
});

function actionsOf(kind: TransferKind, stopping = false) {
  const status: TransferView["status"] =
    kind === "conflict"
      ? { kind, reason: "x", can_replace: true }
      : kind === "failed"
        ? { kind, reason: "x" }
        : { kind };
  return actionsFor({ status, stopping, resume: null });
}

describe("actions", () => {
  it("offers what each state allows", () => {
    expect(actionsOf("queued")).toEqual(["pause", "cancel"]);
    expect(actionsOf("transferring")).toEqual(["pause", "cancel"]);
    expect(actionsOf("paused")).toEqual(["resume", "cancel"]);
    expect(actionsOf("failed")).toEqual(["retry", "cancel"]);
    expect(actionsOf("completed")).toEqual([]);
    expect(actionsOf("cancelled")).toEqual([]);
    expect(actionsOf("transferring", true)).toEqual([]);
  });

  it("tells active from finished states", () => {
    expect(isActive("queued") && isActive("transferring")).toBe(true);
    expect(isActive("paused")).toBe(false);
    const finished: TransferKind[] = ["completed", "failed", "cancelled"];
    expect(finished.every((k) => isFinished(k))).toBe(true);
    expect(isFinished("paused")).toBe(false);
  });
});

describe("text helpers", () => {
  it("formats durations with the two largest units", () => {
    expect(durationText(0)).toBe("0 s");
    expect(durationText(59.6)).toBe("1 min");
    expect(durationText(60)).toBe("1 min");
    expect(durationText(185)).toBe("3 min 5 s");
    expect(durationText(7200)).toBe("2 h");
    expect(durationText(7440)).toBe("2 h 4 min");
    expect(sizeText(1500)).toBe("1.5 kB");
  });

  it("moves to the next unit when rounding reaches it", () => {
    expect(sizeText(999)).toBe("999 B");
    expect(sizeText(1000)).toBe("1.0 kB");
    expect(sizeText(9_949)).toBe("9.9 kB");
    expect(sizeText(9_999)).toBe("10 kB");
    expect(sizeText(999_499)).toBe("999 kB");
    expect(sizeText(999_999)).toBe("1.0 MB");
    expect(sizeText(1_048_575)).toBe("1.0 MB");
    expect(sizeText(999_999_999)).toBe("1.0 GB");
    expect(sizeText(999_999_999_999)).toBe("1.0 TB");
    expect(sizeText(1_500_000_000_000_000)).toBe("1500 TB");
  });
});

it("keeps a unique host label short and identifies a host named like the local machine", () => {
  const names = transferHostNames([
    { id: "ci", label: "Build" },
    { id: "release", label: "Deploy [nightly]" },
    { id: "local-label", label: "This computer" },
  ]);
  expect(transferHostName(names, "ci")).toBe("Build");
  expect(transferHostName(names, "release")).toBe("Deploy [nightly]");
  expect(transferHostName(names, "local-label")).toBe("This computer [local-label]");
  expect(transferHostName(names, "")).toBe("This computer");
});
