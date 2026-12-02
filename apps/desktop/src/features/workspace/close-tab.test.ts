// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { SessionSpec } from "@/ipc/index.ts";

import { closeImpact } from "./close-tab.ts";

const local: SessionSpec = { kind: "local", project: "home" };
const tmux: SessionSpec = { kind: "tmux", hostId: "h", label: "web" };
const mosh: SessionSpec = { kind: "mosh", hostId: "h", label: "web" };

describe("closeImpact", () => {
  it("asks before ending a live local shell, and the answer ends its process", () => {
    expect(closeImpact([{ spec: local, live: true }])).toEqual({
      ask: true,
      ends: true,
      lines: ["This is a local shell. Closing the tab ends its process."],
    });
  });

  it("closes a tab whose sessions ended without a question", () => {
    expect(closeImpact([{ spec: local, live: false }])).toEqual({
      ask: false,
      ends: false,
      lines: [],
    });
  });

  it("says a tmux tab detaches, which ends nothing", () => {
    const impact = closeImpact([{ spec: tmux, live: true }]);
    expect(impact.ask).toBe(true);
    expect(impact.ends).toBe(false);
    expect(impact.lines[0]).toMatch(/detaches it; the session keeps running/u);
  });

  it("says each kind once, in pane order", () => {
    const impact = closeImpact([
      { spec: mosh, live: true },
      { spec: local, live: true },
      { spec: mosh, live: true },
      { spec: tmux, live: true },
    ]);
    expect(impact.ends).toBe(true);
    expect(impact.lines).toEqual([
      "This is a Mosh session. Closing ends the remote process.",
      "This is a local shell. Closing the tab ends its process.",
      "This tab shows a tmux session. Closing the tab detaches it; the session keeps running.",
    ]);
  });

  it("asks nothing for a pane that opens nothing", () => {
    const unavailable: SessionSpec = {
      kind: "unavailable",
      label: "gone",
      message: "the host is gone",
      saved: { kind: "local" },
    };
    expect(closeImpact([{ spec: unavailable, live: true }]).ask).toBe(false);
  });
});
