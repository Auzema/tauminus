// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { SessionSpec } from "@/ipc/index.ts";

import { closeImpact, isLive } from "./close-tab.ts";

const local: SessionSpec = { kind: "local", project: "home" };
const mosh: SessionSpec = { kind: "mosh", hostId: "h", label: "web" };
const serial: SessionSpec = {
  kind: "serial",
  port: {
    path: "/dev/ttyUSB0",
    baud: 115200,
    dataBits: 8,
    parity: "none",
    stopBits: 1,
    flow: "none",
  },
};

describe("closeImpact", () => {
  it("asks before ending a live local shell", () => {
    expect(closeImpact([{ spec: local, live: true }])).toEqual({
      ask: true,
      ends: true,
      endsSession: false,
      closesPort: false,
      lines: ["This is a local shell. Closing the tab ends its process."],
    });
  });

  it("says that closing a lost pane discards its cached screen, whatever ran in it", () => {
    expect(closeImpact([{ spec: mosh, live: false, cached: true }])).toEqual({
      ask: true,
      ends: false,
      endsSession: false,
      closesPort: false,
      lines: ["Closing this tab discards its cached terminal screen."],
    });
  });

  it("closes a tab whose sessions ended without a question", () => {
    expect(closeImpact([{ spec: local, live: false }])).toEqual({
      ask: false,
      ends: false,
      endsSession: false,
      closesPort: false,
      lines: [],
    });
  });

  it("asks once for a mixed tab, with one line for each kind of session", () => {
    const impact = closeImpact([
      { spec: mosh, live: true },
      { spec: local, live: true },
      { spec: mosh, live: true },
    ]);
    expect(impact).toEqual({
      ask: true,
      ends: true,
      endsSession: false,
      closesPort: false,
      lines: [
        "This is a Mosh session. Closing ends the connection; the remote process is unverified.",
        "This is a local shell. Closing the tab ends its process.",
      ],
    });
  });

  it("says a serial port closes, which ends no process", () => {
    expect(closeImpact([{ spec: serial, live: true }])).toEqual({
      ask: true,
      ends: false,
      endsSession: false,
      closesPort: true,
      lines: ["This is a serial port. Closing the tab closes the port."],
    });
    // Beside a local shell, the process that ends decides the answer.
    expect(
      closeImpact([
        { spec: serial, live: true },
        { spec: local, live: true },
      ]),
    ).toMatchObject({ ends: true, closesPort: false });
  });

  it("says what closing one pane does in a pane's words", () => {
    expect(
      closeImpact(
        [
          { spec: local, live: true },
          { spec: serial, live: true },
        ],
        "pane",
      ).lines,
    ).toEqual([
      "This is a local shell. Closing the pane ends its process.",
      "This is a serial port. Closing the pane closes the port.",
    ]);
  });

  it("asks before closing a running plain agent, which ends its process", () => {
    const localAgent: SessionSpec = {
      kind: "plain-agent",
      label: "Codex",
      hostId: null,
      hostLabel: "This computer",
    };
    const remoteAgent: SessionSpec = {
      kind: "plain-agent",
      label: "Codex",
      hostId: "h",
      hostLabel: "web",
    };
    expect(closeImpact([{ spec: localAgent, live: true }])).toEqual({
      ask: true,
      ends: true,
      endsSession: false,
      closesPort: false,
      lines: ["This is an agent in a local terminal. Closing the tab ends its process."],
    });
    expect(closeImpact([{ spec: remoteAgent, live: true }], "pane")).toEqual({
      ask: true,
      ends: false,
      endsSession: true,
      closesPort: false,
      lines: [
        "This is an agent over plain SSH. Closing ends the connection; the remote process is unverified.",
      ],
    });
    expect(closeImpact([{ spec: remoteAgent, live: false }]).ask).toBe(false);
  });

  it.each([
    [{ kind: "host", hostId: "h", label: "web", target: null }, "a terminal"],
    [{ kind: "plain-agent", label: "Codex", hostId: "h", hostLabel: "web" }, "an agent"],
  ] satisfies [SessionSpec, string][])(
    "says that closing one kept on its host ends it there",
    (spec, name) => {
      expect(closeImpact([{ spec, live: true, kept: true }])).toEqual({
        ask: true,
        ends: true,
        endsSession: false,
        closesPort: false,
        lines: [`This is ${name} kept on its host. Closing the tab ends its process.`],
      });
      expect(closeImpact([{ spec, live: true, kept: true, away: true }], "pane").lines).toEqual([
        `This is ${name} kept on its host. Closing the pane ends its process once the host can be reached.`,
      ]);
    },
  );

  it("says of a kept local terminal what it says of any local shell", () => {
    const spec: SessionSpec = { kind: "local", project: "home" };
    expect(closeImpact([{ spec, live: true, kept: true }])).toEqual(
      closeImpact([{ spec, live: true }]),
    );
  });

  const remote: SessionSpec[] = [
    { kind: "host", hostId: "h", label: "web", target: null },
    { kind: "plain-agent", label: "Codex", hostId: "h", hostLabel: "web" },
    mosh,
    { kind: "telnet", hostId: "h", label: "switch" },
  ];
  it.each(remote)("never says that closing a $kind session ends what runs on the host", (spec) => {
    const impact = closeImpact([{ spec, live: true }]);
    expect(impact).toMatchObject({ ask: true, ends: false, endsSession: true });
    expect(impact.lines).toEqual([expect.stringMatching(/ends the connection; .* unverified\.$/u)]);
    // A serial port beside it does not take over the button; a local shell does.
    const port = closeImpact([
      { spec, live: true },
      { spec: serial, live: true },
    ]);
    expect(port).toMatchObject({ endsSession: true, closesPort: false });
    const shell = closeImpact([
      { spec, live: true },
      { spec: local, live: true },
    ]);
    expect(shell).toMatchObject({ ends: true, endsSession: false });
  });

  it("asks nothing for a pane that opens nothing", () => {
    const unavailable: SessionSpec = {
      kind: "unavailable",
      label: "gone",
      message: "the host is gone",
      saved: { kind: "local" },
    };
    expect(closeImpact([{ spec: unavailable, live: true }]).ask).toBe(false);
    // Whether it is there shows soon, and closing it now would end it.
    for (const spec of [unavailable, { kind: "local", project: "home" } as const])
      expect(closeImpact([{ spec, live: true, seeking: true }])).toMatchObject({
        ask: true,
        ends: true,
        lines: ["A terminal that still runs comes back here. Closing the tab ends its process."],
      });
    // Its session was found although the tab does not say what it had.
    expect(closeImpact([{ spec: unavailable, live: true, running: true }])).toMatchObject({
      ask: true,
      ends: true,
      lines: ["Something still runs here. Closing the tab ends its process."],
    });
  });
});

describe("isLive", () => {
  it("counts starting and running sessions as live", () => {
    expect(["starting", "running"].map(isLive)).toEqual([true, true]);
    expect(["exited", "failed", "cached", undefined].map(isLive)).toEqual([
      false,
      false,
      false,
      false,
    ]);
  });
});
