// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { messageOf } from "@/features/hosts/hosts-store.ts";
import {
  DEFAULT_SIDEBAR,
  type SidebarForm,
  type SidebarLayout,
  clampWidth,
  sanitize,
} from "@/features/sidebar/sidebar-layout.ts";
import { TreeState } from "@/features/hosts/tree-state.ts";
import type { LayoutClient } from "@/ipc/index.ts";
import { type FrameMode, INSPECTOR_WIDTH, clampInspector } from "@/app/frame.ts";
import { LatestSave } from "@/app/latest-save.ts";
import type { WindowState, WorkbenchOptions } from "@/app/window-state.ts";
import type { Workbench } from "@/app/workbench.ts";

/**
 * The webview key an older build kept "sidebar hidden" in, read through
 * the settings as `layout.sidebarOpen`. Only a device with no saved sidebar
 * reads it, once: a hidden sidebar becomes the rail.
 */
const LEGACY_SIDEBAR_KEY = "tauminus.sidebar";

/**
 * The sidebar a device with nothing in `state.db` starts with: the rail if
 * an older build saved the sidebar hidden, else the tree. O(1).
 */
export function legacySidebar(storage: Storage | undefined): SidebarLayout {
  try {
    return storage?.getItem(LEGACY_SIDEBAR_KEY) === "0"
      ? { ...DEFAULT_SIDEBAR, form: "rail" }
      : DEFAULT_SIDEBAR;
  } catch {
    return DEFAULT_SIDEBAR;
  }
}

/** Loads and saves this device’s sidebar and inspector layout. */
export class WindowLayout {
  get #state(): WindowState {
    return this.#app.getState();
  }

  readonly #app: Workbench;

  constructor(app: Workbench, options: WorkbenchOptions) {
    this.#app = app;
    this.#layout = options.layout;
    this.#layoutClass = options.initialLayoutClass ?? "desktop";
    const treeError = (message: string) => app.hosts.notify(message);
    this.#trees = {
      desktop: new TreeState(options.layout, treeError),
      phone: new TreeState(options.layout, treeError, "phone"),
    };
  }

  readonly #layout: LayoutClient | undefined;
  readonly #trees: Record<"desktop" | "phone", TreeState>;
  #layoutClass: "desktop" | "phone";
  get isPhone(): boolean {
    return this.#layoutClass === "phone";
  }
  get tree(): TreeState {
    return this.#trees[this.#layoutClass];
  }

  readonly #loadedTrees = new Map<TreeState, Promise<void>>();
  loadDeviceTree(): Promise<void> {
    const tree = this.tree;
    const existing = this.#loadedTrees.get(tree);
    if (existing) return existing;
    const load = tree.load().then((loaded) => {
      if (!loaded) this.#loadedTrees.delete(tree);
    });
    this.#loadedTrees.set(tree, load);
    return load;
  }

  selectDeviceLayout(device: "desktop" | "phone"): void {
    if (this.#layoutClass === device) return;
    this.#layoutClass = device;
    this.#app.workspace.setLayoutClass(device);
    this.#app.tabs.syncWatched();
    this.#app.agentSessions?.setDevice(device);
    void this.loadDeviceTree();
    this.#app.setState({ ...this.#state });
  }

  /** The user changed the sidebar, so a load that finishes later keeps the change. */
  #sidebarTouched = false;

  /** Writes the sidebar one save at a time; a failed save is written again. */
  readonly #sidebarSave = new LatestSave<SidebarLayout>(
    async (sidebar) => {
      await this.#layout?.saveSidebar({ form: sidebar.form, width: sidebar.width });
    },
    (error) => this.#app.hosts.notify(`The sidebar layout could not be saved: ${messageOf(error)}`),
  );

  /** As for the sidebar: a change the user made wins over a late load, and saves run one at a time. */
  #inspectorTouched = false;

  readonly #inspectorSave = new LatestSave<number>(
    async (width) => {
      await this.#layout?.saveInspector({ width });
    },
    (error) =>
      this.#app.hosts.notify(`The Inspector layout could not be saved: ${messageOf(error)}`),
  );

  /**
   * Loads this device's sidebar from `state.db`. A device with none keeps
   * the form an older build left and saves it, so the choice moves into
   * `state.db` once. A change the user made while it loaded wins. A failed
   * load keeps the sidebar showing as it is and says why.
   */
  async loadSidebar(): Promise<void> {
    if (!this.#layout) return;
    let saved: unknown;
    try {
      saved = await this.#layout.sidebar();
    } catch (error) {
      this.#app.hosts.notify(`The sidebar layout could not be read: ${messageOf(error)}`);
      return;
    }
    if (this.#sidebarTouched) return;
    const sidebar = sanitize(saved);
    if (sidebar) this.#app.setState({ ...this.#state, sidebar });
    else void this.#saveSidebar(this.#state.sidebar);
  }

  /**
   * Sets the sidebar's form and the tree's width, the width clamped, and
   * saves them for this device. O(1); saves run one at a time and only the
   * latest waiting one is written. The same layout again saves nothing,
   * unless the last save failed: then it is written again.
   */
  setSidebar(next: SidebarLayout): void {
    const sidebar = { form: next.form, width: clampWidth(next.width) };
    this.#sidebarTouched = true;
    const now = this.#state.sidebar;
    const same = now.form === sidebar.form && now.width === sidebar.width;
    if (same && !this.#sidebarSave.unsaved) return;
    if (!same) this.#app.setState({ ...this.#state, sidebar });
    void this.#saveSidebar(sidebar);
  }

  setSidebarForm(form: SidebarForm): void {
    this.setSidebar({ ...this.#state.sidebar, form });
  }

  /** Resolves whether `sidebar` is stored; true when there is no store to write to. */
  #saveSidebar(sidebar: SidebarLayout): Promise<boolean> {
    return this.#layout ? this.#sidebarSave.save(sidebar) : Promise.resolve(true);
  }

  /**
   * Loads this device's Inspector width from `state.db`. A device with none
   * keeps the default. A change the user made while it loaded wins. A failed
   * load keeps the default and says why.
   */
  async loadInspector(): Promise<void> {
    if (!this.#layout) return;
    let saved: { width?: unknown } | null;
    try {
      saved = await this.#layout.inspector();
    } catch (error) {
      this.#app.hosts.notify(`The Inspector layout could not be read: ${messageOf(error)}`);
      return;
    }
    if (this.#inspectorTouched || typeof saved?.width !== "number") return;
    this.#app.setState({ ...this.#state, inspectorWidth: clampInspector(saved.width) });
  }

  /**
   * Sets the Inspector's width, clamped to 200 to 460 px, and saves it for
   * this device. O(1); saves run one at a time and only the latest waiting
   * one is written. The same width again saves nothing, unless the last save
   * failed: then it is written again.
   */
  setInspectorWidth(width: number): void {
    const next = clampInspector(width);
    this.#inspectorTouched = true;
    const same = this.#state.inspectorWidth === next;
    if (same && !this.#inspectorSave.unsaved) return;
    if (!same) this.#app.setState({ ...this.#state, inspectorWidth: next });
    void this.#saveInspector(next);
  }

  /** Resolves whether `width` is stored; true when there is no store to write to. */
  #saveInspector(width: number): Promise<boolean> {
    return this.#layout ? this.#inspectorSave.save(width) : Promise.resolve(true);
  }

  /**
   * Reset layout (spec 7.5-R2): the sidebar back to the tree at its default
   * width, the Inspector at its default width, every split of every tab
   * even, and a maximised pane back among its tab's. Sizes only: every tab
   * and session stays, and so do the open branches of the tree. Both panel
   * widths are written for this device whatever the panels show, so Reset
   * again retries a write that failed. A toast says what was reset once both
   * are stored, or that a restart would bring the old sizes back. A panel
   * changed before the writes end wins, and the toast is left out: it would
   * describe sizes the panels no longer have. O(n) in the panes of all tabs.
   */
  async resetLayout(): Promise<void> {
    if (this.#layoutClass === "phone") {
      this.#app.setState({ ...this.#state, maximized: undefined });
      try {
        await this.#app.workspace.balanceAll();
        this.#app.toast("Layout reset.", { kind: "ok" });
      } catch {
        this.#app.toast(
          "Layout reset until restart. Pane sizes could not be saved. Choose Reset layout again to retry.",
          { kind: "error" },
        );
      }
      return;
    }
    this.#sidebarTouched = true;
    this.#inspectorTouched = true;
    this.#app.setState({
      ...this.#state,
      sidebar: DEFAULT_SIDEBAR,
      inspectorWidth: INSPECTOR_WIDTH,
      maximized: undefined,
    });
    const layoutRevision = this.#app.workspace.layoutRevision;
    const saved = await Promise.all([
      this.#app.workspace.balanceAll().then(
        () => true,
        () => false,
      ),
      this.#saveSidebar(DEFAULT_SIDEBAR),
      this.#saveInspector(INSPECTOR_WIDTH),
    ]);
    // A later change replaced a default before it was written, and its own
    // save says if it fails.
    const { sidebar, inspectorWidth } = this.#state;
    const moved =
      this.#app.workspace.layoutRevision !== layoutRevision ||
      sidebar.form !== DEFAULT_SIDEBAR.form ||
      sidebar.width !== DEFAULT_SIDEBAR.width ||
      inspectorWidth !== INSPECTOR_WIDTH;
    if (moved) return;
    if (saved.every(Boolean)) {
      this.#app.toast("Layout reset.", { kind: "ok" });
    } else {
      this.#app.toast(
        "Layout reset until restart. Some sizes could not be saved. Choose Reset layout again to retry.",
        { kind: "error" },
      );
    }
  }

  /** The frame's layout changed. A sheet that no longer applies closes. */
  setFrameMode(
    mode: FrameMode,
    device: "desktop" | "phone" = mode === "narrow" ? "phone" : "desktop",
  ): void {
    this.selectDeviceLayout(device);
    if (this.#state.frameMode === mode) return;
    this.#app.setState({
      ...this.#state,
      frameMode: mode,
      navSheet: mode === "narrow" && this.#state.navSheet,
    });
  }

  setNavSheet(open: boolean): void {
    if (this.#state.navSheet === open) return;
    this.#app.setState({ ...this.#state, navSheet: open });
  }

  /**
   * Shows the tree where the user sees it: the sheet of a narrow window,
   * which saves nothing, else the docked tree, which is saved. With
   * `focus`, the tree's search takes the keyboard.
   */
  showTree(focus = false): void {
    if (this.#state.frameMode === "narrow") this.setNavSheet(true);
    else this.setSidebarForm("tree");
    if (focus) this.#app.setState({ ...this.#state, treeFocus: this.#state.treeFocus + 1 });
  }

  /**
   * `hosts.toggle`: a narrow window opens or closes the tree's sheet over
   * the rail; else the sidebar switches between the tree and the rail. The
   * sidebar never disappears.
   */
  toggleSidebar(): void {
    const { frameMode, navSheet, sidebar } = this.#state;
    if (frameMode === "narrow") this.setNavSheet(!navSheet);
    else this.setSidebarForm(sidebar.form === "tree" ? "rail" : "tree");
  }
}
