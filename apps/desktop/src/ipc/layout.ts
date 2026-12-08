// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type InspectorSpec,
  type OpenBranchesSpec,
  type SidebarFormSpec,
  type SidebarSpec,
  type TreeNodeSpec,
  commands,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type { InspectorSpec, OpenBranchesSpec, SidebarFormSpec, SidebarSpec, TreeNodeSpec };

/** Most nodes `flipped` may hold, as the backend checks. */
export const MAX_FLIPPED = 512;

/**
 * The device layout, kept by the backend in `state.db` (ADR 0042): which
 * branches of the sidebar tree are open on this device, the sidebar's form
 * and width, and the Inspector's width. A failed command throws a
 * `SessionCommandError`.
 */
export type LayoutClass = "desktop" | "phone";
export type TabRatios = Record<string, (number | null)[]>;
export type ClassRatios = Partial<Record<string, TabRatios>>;

export interface LayoutClient {
  paneRatios(device: LayoutClass): Promise<ClassRatios>;
  savePaneRatios(device: LayoutClass, tab: string, ratios: TabRatios): Promise<void>;
  /** Hosts open and tab lists closed when nothing was saved. */
  openBranches(device?: LayoutClass): Promise<OpenBranchesSpec>;
  saveOpenBranches(branches: OpenBranchesSpec, device?: LayoutClass): Promise<void>;
  /** The saved form and width, the width clamped; null when none was saved. */
  sidebar(): Promise<SidebarSpec | null>;
  /** Saves the form and the width; the backend clamps the width. */
  saveSidebar(sidebar: SidebarSpec): Promise<void>;
  /** The saved Inspector width, clamped; null when none was saved. */
  inspector(): Promise<InspectorSpec | null>;
  /** Saves the Inspector width; the backend clamps it to 200 to 460. */
  saveInspector(inspector: InspectorSpec): Promise<void>;
}

type Result<T> = Promise<
  | { status: "ok"; data: T }
  | { status: "error"; error: { code: SessionCommandError["code"]; message: string } }
>;

async function unwrap<T>(result: Result<T>): Promise<T> {
  const outcome = await result;
  if (outcome.status === "error") throw new SessionCommandError(outcome.error);
  return outcome.data;
}

export const tauriLayout: LayoutClient = {
  paneRatios: (device) => unwrap(commands.layoutPaneRatios(device)),
  savePaneRatios: async (device, tab, ratios) => {
    await unwrap(commands.layoutSavePaneRatios(device, tab, ratios));
  },
  openBranches: (device) => unwrap(commands.layoutOpenBranches(device ?? null)),
  saveOpenBranches: async (branches, device) => {
    await unwrap(commands.layoutSaveOpenBranches(branches, device ?? null));
  },
  sidebar: () => unwrap(commands.layoutSidebar()),
  saveSidebar: async (sidebar) => {
    await unwrap(commands.layoutSaveSidebar(sidebar));
  },
  inspector: () => unwrap(commands.layoutInspector()),
  saveInspector: async (inspector) => {
    await unwrap(commands.layoutSaveInspector(inspector));
  },
};
