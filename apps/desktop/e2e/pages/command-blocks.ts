// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Locator, Page } from "@playwright/test";

/** The finished commands of a shell pane whose shell marks its prompts. */
export class CommandBlocksPage {
  readonly page: Page;
  readonly pane: Locator;

  constructor(page: Page, pane: Locator) {
    this.page = page;
    this.pane = pane;
  }

  /** The terminal's host, whose padding lies outside the terminal's cells. */
  get host(): Locator {
    return this.pane.getByTestId("terminal-host");
  }

  /** The actions of the command block under the pointer. */
  get block(): Locator {
    return this.pane.getByRole("toolbar", { name: /^Command/u });
  }

  /** The block's Open output, offered when the command's full output was kept. */
  get openOutput(): Locator {
    return this.block.getByRole("button", { name: "Open output" });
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

/** The command blocks of the focused pane. */
export const commandBlocks = (page: Page): CommandBlocksPage =>
  new CommandBlocksPage(page, page.locator('section[data-pane-id][data-focused="true"]'));
