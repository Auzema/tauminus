// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type Locator, type Page, expect } from "@playwright/test";

/** The layout mode the frame reports in `data-frame-mode`. */
export type FrameMode = "wide" | "medium" | "narrow";

/**
 * The window frame: header buttons, the sidebar dock or sheet, the
 * Inspector, the status bar, the tabs and panes of the work area. Every
 * selector for them lives here, so a later change to the frame edits one file.
 */
export class FramePage {
  readonly page: Page;

  constructor(page: Page) {
    this.page = page;
  }

  /** The frame's root element, which carries the mode. */
  get root(): Locator {
    return this.page.locator("[data-frame-mode]");
  }

  async mode(): Promise<FrameMode> {
    const value = await this.root.getAttribute("data-frame-mode");
    if (value !== "wide" && value !== "medium" && value !== "narrow") {
      throw new Error(`unknown frame mode ${value}`);
    }
    return value;
  }

  // Header.
  get sidebarToggle(): Locator {
    return this.page.getByRole("button", { name: /^(Show|Hide) sidebar$/u });
  }
  get inspectorToggle(): Locator {
    return this.page.getByRole("button", { name: /^(Show|Hide) Inspector$/u });
  }
  get searchButton(): Locator {
    return this.page.getByRole("button", { name: "Search commands", exact: true });
  }
  get appMenuButton(): Locator {
    return this.page.getByRole("button", { name: "tauminus" });
  }
  get appMenu(): Locator {
    return this.page.getByRole("menu", { name: "App menu" });
  }

  // Sidebar: a dock in wide and medium, a sheet in narrow.
  get sidebar(): Locator {
    return this.page.getByRole("complementary", { name: "Hosts" });
  }
  get sidebarSheet(): Locator {
    return this.page.getByRole("dialog", { name: "Sidebar" });
  }
  get inspectorSheet(): Locator {
    return this.page.getByRole("dialog", { name: "Inspector" });
  }
  /** The Close button of a sheet. */
  closeSheet(sheet: Locator): Locator {
    return sheet.getByRole("button", { name: "Close", exact: true });
  }

  // Status bar.
  get statusBar(): Locator {
    return this.page.getByRole("contentinfo", { name: "Status bar" });
  }

  // Work area.
  get tabList(): Locator {
    return this.page.getByRole("tablist", { name: "Terminal tabs" });
  }
  get tabs(): Locator {
    return this.page.getByRole("tab");
  }
  tab(options?: Parameters<Page["getByRole"]>[1]): Locator {
    return this.page.getByRole("tab", options);
  }
  get newTabButton(): Locator {
    return this.page.getByRole("button", { name: "New tab" });
  }
  get panes(): Locator {
    return this.page.locator("section[data-pane-id]");
  }
  get focusedPane(): Locator {
    return this.page.locator('section[data-pane-id][data-focused="true"]');
  }
  pane(id: string | null): Locator {
    return this.page.locator(`section[data-pane-id="${id}"]`);
  }
  /** The rows of the focused pane's terminal. */
  get focusedScreen(): Locator {
    return this.focusedPane.locator(".xterm-rows");
  }
  /** The rows of any pane's terminal, in document order. */
  get screens(): Locator {
    return this.page.locator(".xterm-rows");
  }
  screenOf(pane: Locator): Locator {
    return pane.locator(".xterm-rows");
  }
  get terminalInput(): Locator {
    return this.page.getByRole("textbox", { name: "Terminal input" });
  }
  /** The tabs inside the tab list, for a count that ignores any other tab role. */
  get tabsInList(): Locator {
    return this.tabList.getByRole("tab");
  }
  /** The keyboard input of one pane's terminal. */
  inputOf(pane: Locator): Locator {
    return pane.getByRole("textbox", { name: "Terminal input" });
  }
  /** The attribute that carries a pane's id. */
  readonly paneIdAttribute = "data-pane-id";
  async focusedPaneId(): Promise<string | null> {
    return this.focusedPane.getAttribute(this.paneIdAttribute);
  }
  /** The terminal's xterm container, for font and ligature checks. */
  get xterm(): Locator {
    return this.page.locator(".xterm");
  }

  /** Types into the focused terminal and presses Enter, once the pane has focus. */
  async run(command: string): Promise<void> {
    await expect(this.terminalInput).toBeFocused();
    await this.page.keyboard.type(command);
    await expect(this.focusedScreen).toContainText(command);
    await this.page.keyboard.press("Enter");
  }

  /** Waits for the first shell prompt, the sign the app has booted. */
  async ready(): Promise<void> {
    await expect(this.focusedScreen).toContainText("$");
  }

  /** The error that a bad overflow check would show: how far the page scrolls sideways. */
  async sideOverflow(): Promise<number> {
    return this.page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  }
}
