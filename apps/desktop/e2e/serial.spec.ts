// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Serial ports: listed, chosen with their line settings, and opened in a
// tab, against `src/ipc/fake-serial.ts`.

import { expect, test } from "@playwright/test";
import { dialogs, frame, palette as palettePage } from "./pages/index.ts";

test("a serial port opens with the settings chosen", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).screens.first()).toContainText("$");
  await page.keyboard.press("Control+Shift+P");
  await palettePage(page).input.fill("Open a serial port");
  await palettePage(page).input.press("Enter");
  const dialog = dialogs(page).named("Open a serial port");
  await expect(dialog.getByRole("list", { name: "Attached ports" })).toContainText(
    "USB: FTDI FT232R",
  );
  await expect(dialog.getByRole("combobox", { name: "Port" })).toHaveValue("/dev/ttyUSB0");
  // The pickers are drawn by the app: open one, then choose its option.
  await dialog.getByRole("button", { name: "Speed (baud)", exact: true }).click();
  await page.getByRole("option", { name: "9600", exact: true }).click();
  await dialog.getByRole("button", { name: "Parity", exact: true }).click();
  await page.getByRole("option", { name: "Even", exact: true }).click();
  await dialog.getByRole("button", { name: "Data bits", exact: true }).click();
  await page.getByRole("option", { name: "7", exact: true }).click();
  await dialog.getByRole("button", { name: "Open" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(frame(page).tab({ name: /\/dev\/ttyUSB0 9600 7E1/u })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(frame(page).focusedScreen).toContainText("Opened /dev/ttyUSB0 at 9600 baud");
});
