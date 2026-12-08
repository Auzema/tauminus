// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { test } from "@playwright/test";
import { runPhoneDemo } from "./fixtures/phone-demo.ts";

for (const [orientation, viewport] of [
  ["portrait", { width: 390, height: 844 }],
  ["landscape", { width: 844, height: 390 }],
] as const) {
  test.describe("M10 phone demo in " + orientation, () => {
    test.use({ viewport, hasTouch: true });
    test("opens a project, types on the key row, switches tab, answers an agent and saves a file", async ({
      page,
    }) => {
      test.setTimeout(120_000);
      await runPhoneDemo(page);
    });
  });
}
