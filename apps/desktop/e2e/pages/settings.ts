// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type Locator, type Page } from "@playwright/test";

/** The Settings dialog, and the four ways to open it. */
export class SettingsPage {
  readonly page: Page;

  constructor(page: Page) {
    this.page = page;
  }

  get dialog(): Locator {
    return this.page.getByRole("dialog", { name: "Settings" });
  }
  get search(): Locator {
    return this.page.getByRole("searchbox", { name: "Search all settings" });
  }
  /** The sidebar footer's Settings button, a sibling of the sidebar. */
  get footerButton(): Locator {
    return this.page
      .getByRole("complementary", { name: "Hosts" })
      .locator("xpath=..")
      .getByRole("button", { name: "Settings" });
  }

  async openWithShortcut(): Promise<void> {
    await this.page.keyboard.press("Control+,");
  }
  async openFromAppMenu(): Promise<void> {
    await this.page.getByRole("button", { name: "tauminus" }).click();
    await this.page.getByRole("menuitem", { name: "Settings" }).click();
  }
  async openFromPalette(): Promise<void> {
    await this.page.keyboard.press("Control+Shift+P");
    const input = this.page.getByPlaceholder("Type a command");
    await input.fill("Settings");
    await input.press("Enter");
  }

  /** Picks `option` in the select that `field` labels (Theme, Density, Interface font). */
  async choose(field: string, option: string | RegExp): Promise<void> {
    await this.page.getByRole("button", { name: field }).click();
    await this.page.getByRole("option", { name: option }).click();
  }
}
