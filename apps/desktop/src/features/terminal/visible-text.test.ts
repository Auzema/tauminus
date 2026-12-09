// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { MAX_ROUTE_SHOWN, MAX_SHOWN, visibleRouteText, visibleText } from "./visible-text.ts";

describe("visibleText", () => {
  it("keeps ordinary text, newlines and tabs", () => {
    expect(visibleText("rm -rf /\n\techo Máy chủ 🚀")).toBe("rm -rf /\n\techo Máy chủ 🚀");
  });

  it("shows controls and bidirectional overrides instead of obeying them", () => {
    expect(visibleText("a\u001b[31mb\u0007\u007f")).toBe("a^[[31mb^G^?");
    const rlo = String.fromCodePoint(0x202e);
    const pdf = String.fromCodePoint(0x202c);
    expect(visibleText(`ls ${rlo}rm -rf /${pdf}`)).toBe("ls <U+202E>rm -rf /<U+202C>");
    const zwsp = String.fromCodePoint(0x200b);
    expect(visibleText(`r${zwsp}m\u0085`)).toBe("r<U+200B>m<U+0085>");
    const hiddenOnes = [0xad, 0x2060, 0x3164, 0xfe0f, 0xe0041].map((c) => String.fromCodePoint(c));
    expect(visibleText(hiddenOnes.join(""))).toBe("<U+00AD><U+2060><U+3164><U+FE0F><U+E0041>");
    const formatControls = [0x206a, 0x0600].map((c) => String.fromCodePoint(c));
    expect(visibleText(`a${formatControls[0]}b${formatControls[1]}c`)).toBe("a<U+206A>b<U+0600>c");
  });

  it("summarizes text past the limit", () => {
    const text = "x".repeat(MAX_SHOWN + 10);
    expect(visibleText(text)).toBe(`${"x".repeat(MAX_SHOWN)}… 10 more characters`);
  });
});

it("distinguishes route characters, their literal spellings and the route separators", () => {
  expect(visibleRouteText("a\u0007b^G")).toBe("a^Gb<U+005E>G");
  expect(visibleRouteText("x\u206a\u0600y")).toBe("x<U+206A><U+0600>y");
  expect(visibleRouteText("\u200e<U+200E><U+003C>")).toBe("<U+200E><U+003C>U+200E><U+003C>U+003C>");
  expect(visibleRouteText("a → b: c\n\t")).toBe("a <U+2192> b<U+003A> c^J^I");
  expect(visibleRouteText("C:\\Résumé 研究 🚀")).toBe("C:\\Résumé 研究 🚀");
  expect(visibleRouteText(" a b  c\u00a0d ")).toBe("<U+0020>a b<U+0020><U+0020>c<U+00A0>d<U+0020>");
  const longRoute = "/srv/" + "a".repeat(MAX_ROUTE_SHOWN + 10);
  expect(visibleRouteText(longRoute)).toBe(
    `/srv/${"a".repeat(MAX_ROUTE_SHOWN - 5)}… 15 more characters`,
  );
});
