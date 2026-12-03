// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { LISTING_KINDS, type ListingKind, type Panel, panelOf } from "./project-browser.ts";

describe("what the browser shows for each listing state", () => {
  const connected: Record<ListingKind, Panel> = {
    loading: "loading",
    ready: "list",
    denied: "list",
    timedOut: "retry",
    failed: "retry",
    offline: "reconnect",
  };

  it("follows the table while the host is connected", () => {
    expect(LISTING_KINDS.map((kind) => panelOf(kind, false))).toEqual(
      LISTING_KINDS.map((kind) => connected[kind]),
    );
  });

  it("offers Reconnect in every listing state once the host is confirmed disconnected", () => {
    expect(LISTING_KINDS.map((kind) => panelOf(kind, true))).toEqual(
      LISTING_KINDS.map(() => "reconnect"),
    );
  });

  it("never leaves a state whose only action is Try again while the host is disconnected", () => {
    expect(LISTING_KINDS.filter((kind) => panelOf(kind, true) === "retry")).toEqual([]);
  });
});
