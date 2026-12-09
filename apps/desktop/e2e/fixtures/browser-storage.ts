// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, type Page } from "@playwright/test";

export async function expectCleanBrowserStorage(page: Page, commandMarker: string): Promise<void> {
  const storedKeys = await page.evaluate((marker) => {
    const unexpectedKeys = (store: Storage) => {
      const keys: string[] = [];
      for (let i = 0; i < store.length; i++) {
        const key = store.key(i);
        if (key === null) continue;
        const value = store.getItem(key);
        if (key.startsWith("tauminus.") || key.includes(marker) || value?.includes(marker))
          keys.push(key);
      }
      return keys;
    };
    return { local: unexpectedKeys(localStorage), session: unexpectedKeys(sessionStorage) };
  }, commandMarker);
  expect(storedKeys).toEqual({ local: [], session: [] });
}
