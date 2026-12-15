// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { diagnosticPort } from "./task-port-diagnostic.ts";

describe("diagnosticPort", () => {
  it.each([
    ["Error: listen EADDRINUSE: address already in use 127.0.0.1:3000", 3000],
    ["Error: listen EADDRINUSE: address already in use 0.0.0.0:3000", 3000],
    // Node with no host, or with host "::".
    ["Error: listen EADDRINUSE: address already in use :::3000", 3000],
    ["listen tcp 127.0.0.1:8080: bind: address already in use", 8080],
    ["listen tcp 0.0.0.0:8080: bind: address already in use", 8080],
    // Go with ":8080" and with "[::]:8080".
    ["listen tcp :8080: bind: address already in use", 8080],
    ["listen tcp [::]:8080: bind: address already in use", 8080],
  ])("reads the port from %s", (line, port) => {
    expect(diagnosticPort(line)).toBe(port);
  });

  it.each([
    "Example: Error: listen EADDRINUSE: address already in use :::3000",
    "Error: listen EADDRINUSE: address already in use :::3000 token=private",
    "Error: listen EADDRINUSE: address already in use ::3000",
    "Error: listen EADDRINUSE: address already in use :3000",
    "Error: listen EADDRINUSE: address already in use :::0",
    "Error: listen EADDRINUSE: address already in use :::65536",
    "listen tcp :::8080: bind: address already in use",
    "listen tcp [::]8080: bind: address already in use",
    "listen tcp 10.0.0.5:8080: bind: address already in use",
  ])("ignores %s", (line) => {
    expect(diagnosticPort(line)).toBeUndefined();
  });
});
