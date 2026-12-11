// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type Locator, type Page, expect } from "@playwright/test";

/**
 * The command input under a shell pane whose shell marks its prompts, and
 * the hover actions of a finished command's block.
 */
export class CommandInputPage {
  readonly page: Page;
  readonly pane: Locator;

  constructor(page: Page, pane: Locator) {
    this.page = page;
    this.pane = pane;
  }

  /** The strip under the terminal; it stays while the pane's shell marks prompts. */
  get strip(): Locator {
    return this.pane.getByTestId("composer");
  }

  get field(): Locator {
    return this.strip.getByRole("textbox", { name: /^Command for /u });
  }

  get chips(): Locator {
    return this.strip.getByLabel("Session context").locator(".tm-composer-chip");
  }

  /** The actions of the command block under the pointer. */
  get block(): Locator {
    return this.pane.getByRole("region", { name: /^Command/u });
  }

  /**
   * Waits for the strip and for the grid's one resize it brings, so a test's
   * next keys do not race it (a resize closes an open completion list).
   */
  async ready(): Promise<void> {
    await expect(this.strip).toBeAttached();
    const rows = this.pane.locator(".xterm-rows > div");
    await expect(async () => {
      const before = await rows.count();
      await this.page.waitForTimeout(150);
      expect(await rows.count()).toBe(before);
    }).toPass();
  }

  /** Moves the pointer over the last terminal row that shows `text`. */
  async hoverText(text: string): Promise<void> {
    const rows = await this.pane.locator(".xterm-rows > div").allTextContents();
    const row = rows.findLastIndex((line) => line.includes(text));
    if (row < 0) throw new Error(`no row shows ${text}`);
    await this.hoverRow(row);
  }

  /** Moves the pointer over the terminal row `row` (0 is the top), at its left. */
  async hoverRow(row: number): Promise<void> {
    const screen = this.pane.locator(".xterm-screen");
    const box = await screen.boundingBox();
    const cell = await this.pane.locator(".xterm-rows > div").first().boundingBox();
    if (!box || !cell) throw new Error("no terminal on screen");
    await this.page.mouse.move(box.x + 12, box.y + cell.height * (row + 0.5));
  }
}

/** The command input of the focused pane. */
export const commandInput = (page: Page): CommandInputPage =>
  new CommandInputPage(page, page.locator('section[data-pane-id][data-focused="true"]'));
