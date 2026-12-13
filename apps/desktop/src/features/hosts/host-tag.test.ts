// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";

import { hostTag, tagLabelError } from "./host-tag.ts";

it("shows prod in neutral on a production host that set no tag of its own", () => {
  expect(hostTag(true, undefined)).toEqual({ label: "prod", color: "neutral" });
  expect(hostTag(false, undefined)).toBeNull();
  // A colour alone keeps the default text.
  expect(hostTag(true, { color: "red" })).toEqual({ label: "prod", color: "red" });
  expect(hostTag(false, { color: "red" })).toBeNull();
});

it("shows the host's own text, and none when it cleared it, whatever the environment", () => {
  expect(hostTag(false, { text: "edge", color: "blue" })).toEqual({ label: "edge", color: "blue" });
  expect(hostTag(true, { text: "" })).toBeNull();
  expect(hostTag(true, { text: "live", color: "pink" })).toEqual({
    label: "live",
    color: "neutral",
  });
});

it("accepts at most 12 letters, digits, dots, dashes and underscores", () => {
  for (const ok of ["", "prod", "eu-west_1.a", "sản-xuất", "abcdefghijkl"]) {
    expect(tagLabelError(ok)).toBeNull();
  }
  expect(tagLabelError("abcdefghijklm")).toBe("Use 12 characters or fewer");
  for (const bad of ["two words", "a/b", "<b>"]) {
    expect(tagLabelError(bad)).toBe("Use letters, digits, dots, dashes or underscores");
  }
});
