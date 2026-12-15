// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { ForwardSpec, ForwardState } from "@/ipc/index.ts";

import { tunnelUrl } from "./tunnels.ts";

const rule = (kind: ForwardSpec["kind"], bind: string): ForwardSpec => ({
  id: "web",
  label: "web",
  kind,
  bind,
  port: 8080,
  toHost: kind === "dynamic" ? null : "localhost",
  toPort: kind === "dynamic" ? null : 3000,
});

const listening: ForwardState = {
  host: "h1",
  rule: "web",
  port: 8080,
  transportConnected: true,
  starting: false,
  exposed: false,
  applying: false,
  open: 0,
  total: 0,
  resets: 0,
  ended: null,
  phase: "active",
  failure: null,
  service: { state: "notApplicable", at: null, cause: null },
  running: null,
};

describe("tunnelUrl", () => {
  it.each([
    ["loopback", "http://localhost:8080"],
    ["127.0.0.1", "http://localhost:8080"],
    ["::1", "http://localhost:8080"],
    ["any", "http://localhost:8080"],
    ["0.0.0.0", "http://127.0.0.1:8080"],
    ["::", "http://[::1]:8080"],
    ["192.168.1.20", "http://192.168.1.20:8080"],
    ["fd00::20", "http://[fd00::20]:8080"],
  ])("copies a reachable URL for a local rule bound to %s", (bind, url) => {
    expect(tunnelUrl(rule("local", bind), listening)).toBe(url);
  });

  it.each(["any", "0.0.0.0", "::"])(
    "has no URL for a remote rule on every address of the SSH host (%s)",
    (bind) => {
      expect(tunnelUrl(rule("remote", bind), listening)).toBeUndefined();
    },
  );

  it("has no URL until the tunnel listens, or for a SOCKS rule", () => {
    expect(tunnelUrl(rule("local", "0.0.0.0"), { ...listening, port: null })).toBeUndefined();
    expect(tunnelUrl(rule("dynamic", "0.0.0.0"), listening)).toBeUndefined();
  });
});
