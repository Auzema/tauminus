// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { expectCleanBrowserStorage } from "./fixtures/browser-storage.ts";

const marker = "synthetic-review-marker";
for (const area of ["localStorage", "sessionStorage"] as const) {
  for (const [key, value] of [
    ["length", `contains ${marker}`],
    ["tauminus.fixture", "ordinary"],
    [`fixture-${marker}`, "ordinary"],
  ] as const) {
    test(`the demo storage assertion identifies ${key} in ${area}`, async ({ page }) => {
      const url = "http://storage.test/";
      await page.route(url, (route) =>
        route.fulfill({ contentType: "text/html", body: "<p></p>" }),
      );
      await page.goto(url);
      await page.evaluate(
        (entry) => {
          const store = window[entry.area];
          store.setItem("ordinary", "allowed");
          store.setItem(entry.key, entry.value);
        },
        { area, key, value },
      );
      await expect(expectCleanBrowserStorage(page, marker)).rejects.toThrow(JSON.stringify(key));
      await page.evaluate((entry) => window[entry.area].removeItem(entry.key), { area, key });
      await expectCleanBrowserStorage(page, marker);
    });
  }
}
