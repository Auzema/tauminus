// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";

import { countText } from "./count.ts";

it("uses the singular noun only for a count of one", () => {
  expect(countText(0, "line")).toBe("0 lines");
  expect(countText(1, "line")).toBe("1 line");
  expect(countText(2, "item")).toBe("2 items");
  expect(countText(1, "match", "matches")).toBe("1 match");
  expect(countText(3, "match", "matches")).toBe("3 matches");
});
