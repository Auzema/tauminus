// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";
import { guideKey } from "./plan.ts";
import { finishWelcome, shouldWelcome } from "./first-run.ts";

it("opens on a fresh profile and stays dismissed after restart", () => {
  const values = new Map<string, string>();
  const storage = {
    getItem: (key: string) => values.get(key) ?? null,
    setItem: (key: string, value: string) => {
      values.set(key, value);
    },
  };
  expect(shouldWelcome(storage)).toBe(true);
  finishWelcome(storage);
  expect(values.get(guideKey)).toBe("seen");
  expect(shouldWelcome(storage)).toBe(false);
  expect(shouldWelcome(undefined)).toBe(false);
});
