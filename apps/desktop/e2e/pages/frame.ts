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
  get header(): Locator {
    return this.page.getByRole("banner");
  }
  /**
   * The header's sidebar button: it switches between the tree and the rail,
   * or opens the tree's sheet in a narrow window.
   */
  get sidebarToggle(): Locator {
    return this.header.getByRole("button", {
      name: /^(Collapse sidebar|Expand sidebar|Show hosts|Hide hosts)$/u,
    });
  }
  get inspectorToggle(): Locator {
    return this.page.getByRole("button", { name: /^(Show|Hide) Inspector$/u });
  }
  get searchButton(): Locator {
    return this.header.getByRole("button", { name: "Search commands", exact: true });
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
  /** The tree of hosts, projects and tabs in the sidebar. */
  get hostTree(): Locator {
    return this.sidebar.getByRole("tree", { name: "Hosts and projects" });
  }
  /** A host's row: This computer or a saved host, by its name. */
  host(name: string): Locator {
    return this.hostTree
      .getByRole("treeitem", { name, exact: true })
      .and(this.page.locator('[aria-level="1"]'));
  }
  /** A project's row, by its name. */
  project(name: string): Locator {
    return this.hostTree
      .getByRole("treeitem", { name, exact: true })
      .and(this.page.locator('[aria-level="2"]'));
  }
  /**
   * Imports every alias of ~/.ssh/config that is not added yet, in Add
   * host's Import from SSH config, and waits for the dialog to close.
   */
  async importSshConfig(): Promise<void> {
    await this.addHostButton.click();
    // Phone keeps the SSH tab. Desktop groups import with connection creation.
    const role = (await this.addHostDialog.evaluate((el) =>
      el.classList.contains("tm-phone-host-page"),
    ))
      ? "tab"
      : "button";
    await this.addHostDialog
      .getByRole(role, { name: "Import from SSH config", exact: true })
      .click();
    await this.importListedSshConfig();
  }
  /**
   * In Add host's Import from SSH config, reads ~/.ssh/config, imports
   * every alias not added yet, and waits for the dialog to close.
   */
  async importListedSshConfig(): Promise<void> {
    const dialog = this.addHostDialog;
    await dialog.getByRole("button", { name: "Read ~/.ssh/config", exact: true }).click();
    const list = dialog.getByRole("list", { name: "Hosts in ~/.ssh/config" });
    await expect(list).toBeVisible();
    const open = list.getByRole("checkbox").and(this.page.locator(':not([aria-disabled="true"])'));
    for (const box of await open.all()) {
      // oxlint-disable-next-line no-await-in-loop -- one row after another, as a person ticks them
      await box.check();
    }
    await dialog.getByRole("button", { name: /^Import selected/u }).click();
    await expect(dialog).toHaveCount(0);
  }
  /** The bottom bar's button that opens Add host. */
  get addHostButton(): Locator {
    return this.sidebar.getByRole("button", { name: "Add host", exact: true });
  }
  /** The Add host dialog. */
  get addHostDialog(): Locator {
    return this.page.getByRole("dialog", { name: "Add host" });
  }
  /**
   * Saves a host through Add host without connecting, and waits for the
   * dialog to close. The user is `me` unless given, as the fake hosts sign
   * in a blank one. Protocol, forwards and the rest are set in Edit host.
   */
  async addHost(fields: {
    name: string;
    address: string;
    user?: string;
    port?: number;
  }): Promise<void> {
    await this.addHostButton.click();
    const dialog = this.addHostDialog;
    const field = (name: string) => dialog.getByRole("textbox", { name, exact: true });
    await field("Host name or IP").fill(fields.address);
    if (fields.port !== undefined) await field("Port").fill(String(fields.port));
    await field("User name").fill(fields.user ?? "me");
    await field("Name").fill(fields.name);
    await dialog.getByRole("button", { name: "Save host", exact: true }).click();
    await expect(dialog).toHaveCount(0);
  }
  /** Opens a saved host's edit form from its menu, and returns Host tools, which holds it. */
  async editHost(name: string): Promise<Locator> {
    await this.hostAction(name, "Edit host");
    const tools = this.page.getByRole("dialog", { name: "Host tools" });
    await expect(tools.getByRole("heading", { name: `Edit ${name}` })).toBeVisible();
    return tools;
  }
  /** Waits for the host or group form to leave after a save, then closes Host tools. */
  async closeHostTools(): Promise<void> {
    const tools = this.page.getByRole("dialog", { name: "Host tools" });
    await expect(tools.getByRole("button", { name: "Add host", exact: true })).toBeVisible();
    await tools.getByRole("button", { name: "Close", exact: true }).click();
    await expect(tools).toHaveCount(0);
  }
  /** The menu of a host's row, opened from its More actions button. */
  async openHostMenu(name: string): Promise<Locator> {
    const cardHeader = this.sidebar
      .getByRole("region", { name, exact: true })
      .locator(".tm-phone-host-heading");
    await this.host(name)
      .or(cardHeader)
      .getByRole("button", { name: `More actions for ${name}`, exact: true })
      .click();
    const actionList = { name: `Actions for ${name}`, exact: true };
    const menu = this.page
      .getByRole("menu", actionList)
      .or(this.page.getByRole("dialog", actionList));
    await expect(menu).toBeVisible();
    return menu;
  }
  /** Runs an entry of a host's menu: Connect, Files, Check environment…, Edit host, Edit group. */
  async hostAction(name: string, action: string): Promise<void> {
    const menu = await this.openHostMenu(name);
    const entry = { name: action, exact: true };
    await menu.getByRole("menuitem", entry).or(menu.getByRole("button", entry)).click();
  }
  /** Connects to a saved host from its menu. */
  async connectHost(name: string): Promise<void> {
    await this.hostAction(name, "Connect");
  }
  /** Runs an entry of the sidebar's More menu: Vault, Sync, New group. */
  async sidebarAction(action: string): Promise<void> {
    await this.sidebar.getByRole("button", { name: "More sidebar actions" }).click();
    await this.page
      .getByRole("menu", { name: "Sidebar actions" })
      .getByRole("menuitem", { name: action, exact: true })
      .click();
  }
  /** The sidebar as an icon rail: docked in its place, and always in a narrow window. */
  get rail(): Locator {
    return this.page.getByRole("navigation", { name: "Hosts (collapsed)" });
  }
  /** A host's button on the rail, by its name. */
  railHost(name: string): Locator {
    return this.rail.getByRole("list", { name: "Hosts with projects" }).getByRole("button", {
      name: new RegExp(`^${name.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&")},`, "u"),
    });
  }
  /** A rail host's flyout of projects and tabs. */
  flyout(host: string): Locator {
    return this.page.getByRole("dialog", { name: `${host} projects and tabs` });
  }
  /** The edge between the sidebar and the work area, dragged to resize. */
  get sidebarEdge(): Locator {
    return this.page.getByRole("separator", { name: "Resize sidebar" });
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
  /** What scrolls sideways: the tabs and the New tab button after them. */
  get tabScroller(): Locator {
    return this.tabList.locator("xpath=..");
  }
  /** The tabs of the strip: those of the shown project only. */
  get tabs(): Locator {
    return this.tabList.getByRole("tab");
  }
  tab(options?: Parameters<Page["getByRole"]>[1]): Locator {
    return this.tabList.getByRole("tab", options);
  }
  /** The vendor mark a tab shows, such as an agent CLI's or PowerShell's. */
  tabMark(tab: Locator): Locator {
    return tab.locator("[data-mark]");
  }
  /** A file tab of the strip, after the terminal tabs: `path`'s, or any. */
  fileTab(path?: string): Locator {
    return this.tabList.locator(
      path === undefined ? "[data-file-tab]" : `[data-file-tab="${path}"]`,
    );
  }
  /** The question before a tab closes, which a live session raises. */
  get closeTabDialog(): Locator {
    return this.page.getByRole("dialog", { name: /^Close .*\?$/u });
  }
  get newTabButton(): Locator {
    return this.page.getByRole("button", { name: "New tab" });
  }
  /** The New tab launcher, open under the New tab button. */
  get launcher(): Locator {
    return this.page.getByRole("menu", { name: /^New tab on /u });
  }
  /** Opens a tab from New tab with the default shell, the row marked default. */
  async newTab(): Promise<void> {
    await this.newTabButton.click();
    await this.launcher.getByRole("menuitem").filter({ hasText: "default" }).first().click();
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
