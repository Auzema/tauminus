// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";

import { hostTag, tagLabelError } from "./host-tag.ts";

it("shows the host's own text, and none when it cleared it, whatever the environment", () => {
  expect(hostTag({ color: "red" })).toBeNull();
  expect(hostTag({ text: "edge", color: "blue" })).toEqual({ label: "edge", color: "blue" });
  expect(hostTag({ text: "" })).toBeNull();
  expect(hostTag({ text: "live", color: "pink" })).toEqual({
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
