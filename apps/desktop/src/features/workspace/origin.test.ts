// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { SessionSpec } from "@/ipc/index.ts";

import { originOf, tabOriginOf } from "./origin.ts";

const DIRECT = { kind: "direct" } as const;
const local: SessionSpec = { kind: "local", project: "home" };
const tmux: SessionSpec = { kind: "tmux", hostId: "h", label: "jobs" };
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

describe("originOf", () => {
  it("names where a session runs when the project does not say it", () => {
    expect(originOf(tmux)).toEqual({ kind: "tmux", label: "tmux session on jobs" });
    expect(originOf(serial)).toEqual({ kind: "serial", label: "Serial port /dev/ttyUSB0" });
    expect(
      originOf({
        kind: "ssh",
        target: { destination: { user: "me", host: "box.test", port: 22 }, route: DIRECT },
      }),
    ).toMatchObject({ kind: "remote", label: expect.stringMatching(/^SSH to .*box\.test/u) });
    expect(originOf({ kind: "telnet", hostId: "h", label: "router" })).toEqual({
      kind: "remote",
      label: "Telnet to router",
    });
    expect(originOf({ kind: "mosh", hostId: "h", label: "web" })).toEqual({
      kind: "remote",
      label: "Mosh to web",
    });
  });

  it("gives a plain shell of the project's host no mark", () => {
    expect(originOf(local)).toBeUndefined();
    expect(originOf(undefined)).toBeUndefined();
    expect(
      originOf({
        kind: "host",
        hostId: "h",
        label: "web",
        target: { destination: { user: "me", host: "web.test", port: 22 }, route: DIRECT },
      }),
    ).toBeUndefined();
  });
});

describe("tabOriginOf", () => {
  it("takes the first pane that has an origin", () => {
    expect(tabOriginOf([local, serial, tmux])?.kind).toBe("serial");
    expect(tabOriginOf([local, local])).toBeUndefined();
  });
});
