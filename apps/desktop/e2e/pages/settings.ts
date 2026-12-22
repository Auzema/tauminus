// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type Locator, type Page } from "@playwright/test";

/** The Settings dialog, and the three ways to open it. */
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

  async open(): Promise<void> {
    if (await this.footerButton.isVisible()) await this.footerButton.click();
    else await this.openFromPalette();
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

  /** Opens a group from the nav. */
  async group(name: string): Promise<void> {
    await this.dialog
      .getByRole("navigation", { name: "Settings groups" })
      .getByRole("button", { name })
      .click();
  }

  /** Opens a folded part of the group on screen. */
  async unfold(name: string): Promise<void> {
    await this.dialog.locator("summary").getByText(name, { exact: true }).click();
  }

  /** The key button of an action in the Keyboard shortcuts group. */
  shortcutKey(action: string): Locator {
    return this.dialog.getByRole("button", {
      name: new RegExp(`^(Edit shortcut|Recording a shortcut) for ${action}\\b`),
    });
  }

  /** Records `keys` (a Playwright chord such as "Control+Alt+N") for `action`. */
  async record(action: string, keys: string): Promise<void> {
    await this.shortcutKey(action).click();
    await this.page.keyboard.press(keys);
  }

  /** A host's Tag section in Connections & hosts, Host scope. */
  get tag(): Locator {
    return this.dialog.getByRole("region", { name: "Display label", exact: true });
  }
  get tagText(): Locator {
    return this.tag.getByRole("textbox", { name: "Display label" });
  }
  tagColour(name: string): Locator {
    return this.tag
      .getByRole("radiogroup", { name: "Display label colour" })
      .getByRole("radio", { name });
  }

  /** Picks `option` in the select that `field` labels (Theme, Density, Interface font). */
  async choose(field: string, option: string | RegExp): Promise<void> {
    await this.page.getByRole("button", { name: field, exact: true }).click();
    await this.page.getByRole("option", { name: option }).click();
  }
}
