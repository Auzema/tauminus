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
    for (const english of appearance) {
      const shown = byId(english.id);
      expect(shown?.description, english.id).not.toBe(english.description);
      expect(shown?.label, english.id).not.toBe(english.label);
    }
  });

  it("finds the text size, avatar and motion settings by their Vietnamese words", () => {
    for (const [query, id] of [
      ["cỡ chữ giao diện", "appearance.uiSize"],
      ["ảnh đại diện", "appearance.avatars"],
      ["giảm chuyển động", "appearance.motion"],
    ] as const) {
      expect(
        searchEntries(vietnamese, query).map((entry) => entry.id),
        query,
      ).toContain(id);
    }
  });

  it("still finds a translated setting by its English label", () => {
    expect(searchEntries(vietnamese, "reduce motion").map((entry) => entry.id)).toContain(
      "appearance.motion",
    );
  });
});
