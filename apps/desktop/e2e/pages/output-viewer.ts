// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Locator, Page } from "@playwright/test";

/** A command's full output, shown over the window. */
export class OutputViewerPage {
  readonly page: Page;

  constructor(page: Page) {
    this.page = page;
  }

  get dialog(): Locator {
    return this.page.getByRole("dialog", { name: "Command output" });
  }
  /** The rows the viewer's terminal draws. */
  get screen(): Locator {
    return this.dialog.locator(".xterm-rows");
  }
  get find(): Locator {
    return this.dialog.getByRole("searchbox", { name: "Find in output" });
  }
  get copy(): Locator {
    return this.dialog.getByRole("button", { name: "Copy output" });
  }
  /** A History row's Full output. */
  static inRow(row: Locator): Locator {
    return row.getByRole("button", { name: "Full output" });
  }
  /** In Settings, how much is kept. */
  static usage(settings: Locator): Locator {
    return settings.getByText(/ · \d+ commands? · /u);
  }
  /** In Settings, deletes all full output, confirmed. */
  static async deleteAll(settings: Locator): Promise<void> {
    await settings.getByRole("button", { name: "Delete all full output..." }).click();
    await settings.getByRole("button", { name: "Delete full output" }).click();
  }
  async close(): Promise<void> {
    await this.dialog.getByRole("button", { name: "Close" }).click();
  }
}

/** The output viewer. */
export const outputViewer = (page: Page): OutputViewerPage => new OutputViewerPage(page);
