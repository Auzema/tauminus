// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { CATALOG } from "./catalog.ts";
import { translatedCatalog } from "./catalog-language.ts";
import { searchEntries } from "./search.ts";

describe("translatedCatalog", () => {
  const vietnamese = translatedCatalog(CATALOG, "vi");
  const byId = (id: string) => vietnamese.find((entry) => entry.id === id);

  it("translates the label and description of every Appearance setting", () => {
    const appearance = CATALOG.filter((entry) => entry.group === "appearance");
    expect(appearance.length).toBeGreaterThan(0);
    // The ids left in English, so a failure names each of them.
    const untranslated = (field: "label" | "description") =>
      appearance
        .filter((english) => byId(english.id)?.[field] === english[field])
        .map((english) => english.id);
    expect(untranslated("description")).toEqual([]);
    expect(untranslated("label")).toEqual([]);
  });

  it("finds the text size, avatar and motion settings by their Vietnamese words", () => {
    const missed = (
      [
        ["cỡ chữ giao diện", "appearance.uiSize"],
        ["ảnh đại diện", "appearance.avatars"],
        ["giảm chuyển động", "appearance.motion"],
      ] as const
    ).filter(([query, id]) => !searchEntries(vietnamese, query).some((entry) => entry.id === id));
    // A failure names the queries that did not find their setting.
    expect(missed).toEqual([]);
  });

  it("still finds a translated setting by its English label", () => {
    expect(searchEntries(vietnamese, "reduce motion").map((entry) => entry.id)).toContain(
      "appearance.motion",
    );
  });
});
