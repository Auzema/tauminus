// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Locator, Page } from "@playwright/test";

/** The find bar of a terminal pane. */
export class TerminalFindPage {
  readonly page: Page;
  readonly pane: Locator;

  constructor(page: Page, pane: Locator) {
    this.page = page;
    this.pane = pane;
  }

  get bar(): Locator {
    return this.pane.getByRole("search", { name: "Find in terminal" });
  }

  get field(): Locator {
    return this.bar.getByRole("textbox", { name: "Find" });
  }

  /** "3 of 12", "No results", or why the pattern is not one, as shown. */
  get count(): Locator {
    return this.bar.locator(".tm-find-count");
  }

  /** What a screen reader is told. */
  get said(): Locator {
    return this.bar.getByRole("status");
  }

  button(name: "Match case" | "Regular expression" | "In this command" | "Close find"): Locator {
    return this.bar.getByRole("button", { name, exact: true });
  }

  /** Opens the bar with its shortcut: Cmd+F on macOS, Ctrl+Shift+F elsewhere. */
  async open(): Promise<void> {
    await this.page.keyboard.press(process.platform === "darwin" ? "Meta+F" : "Control+Shift+F");
  }
}

/** The find bar of the focused pane. */
export const terminalFind = (page: Page): TerminalFindPage =>
  new TerminalFindPage(page, page.locator('section[data-pane-id][data-focused="true"]'));
