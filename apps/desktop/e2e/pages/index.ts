// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Page } from "@playwright/test";

import { DialogsPage } from "./dialogs.ts";
import { FramePage } from "./frame.ts";
import { PalettePage } from "./palette.ts";
import { SettingsPage } from "./settings.ts";

export { DialogsPage, FramePage, PalettePage, SettingsPage };
export type { FrameMode } from "./frame.ts";

/** The frame around the work area, tabs and panes. */
export const frame = (page: Page): FramePage => new FramePage(page);
/** The command palette. */
export const palette = (page: Page): PalettePage => new PalettePage(page);
/** Dialogs by name. */
export const dialogs = (page: Page): DialogsPage => new DialogsPage(page);
/** The Settings dialog. */
export const settings = (page: Page): SettingsPage => new SettingsPage(page);
