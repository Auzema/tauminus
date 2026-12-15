// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { SettingView } from "@/ipc/index.ts";

import { valueOf } from "./appearance.ts";

// One reader per setting this dialog registers (EPIC decision D9). Each takes
// the list the store returns and answers with the typed value, or the
// default when the store does not hold the setting. The shell calls these.

type LaunchMode = "restore" | "terminal";

/**
 * The saved key bindings (`input.keymap`), as the text the store holds, or
 * `undefined` when the store does not hold the setting. `features/keymap/editing.ts`
 * reads the text.
 */
export function readKeymap(views: readonly SettingView[]): string | undefined {
  const value = valueOf(views, "input.keymap");
  return typeof value === "string" ? value : undefined;
}

/** What opens when the app starts (`workspace.onLaunch`). */
export function readLaunchMode(views: readonly SettingView[]): LaunchMode {
  return valueOf(views, "workspace.onLaunch") === "terminal" ? "terminal" : "restore";
}

/** Whether the first-launch hint has shown on this device (`start.hintShown`). */
export function readHintShown(views: readonly SettingView[]): boolean {
  return valueOf(views, "start.hintShown") === true;
}

/**
 * How long a finished agent stays awake off screen, in milliseconds, or
 * `undefined` while agent sleep is off (`agents.sleepAfter`, spec 10-R10).
 */
export function readAgentSleepMs(views: readonly SettingView[]): number | undefined {
  const value = valueOf(views, "agents.sleepAfter");
  return value === "15" || value === "30" || value === "60" ? Number(value) * 60_000 : undefined;
}

/** Whether the collapsed sidebar shows names under host icons (`workspace.railLabels`). */
export function readRailLabels(views: readonly SettingView[]): boolean {
  return valueOf(views, "workspace.railLabels") !== false;
}

/** Whether project rows show their GitHub owner's avatar (`appearance.avatars`). */
export function readShowAvatars(views: readonly SettingView[]): boolean {
  return valueOf(views, "appearance.avatars") !== false;
}

/** Read the file tree, editor and transfer preferences from the current app scope. */
export function readFileSettings(views: readonly SettingView[]) {
  const indent = valueOf(views, "files.tabSize");
  const destination = valueOf(views, "files.destination");
  return {
    hidden: valueOf(views, "files.hidden") === true,
    doubleClick: valueOf(views, "files.open") === "double",
    preview: valueOf(views, "files.preview") === "preview",
    wrap: valueOf(views, "files.wrap") !== false,
    indent: indent === "2" || indent === "4" ? Number(indent) : undefined,
    destination: typeof destination === "string" ? destination : "",
  };
}

/** Whether the editor saves files by itself after a pause in typing (`files.autoSave`). */
export function readAutoSave(views: readonly SettingView[]): boolean {
  return valueOf(views, "files.autoSave") !== false;
}

/** Whether the sidebar shows the Agents region (`workspace.agentsRegion`). */
export function readAgentsRegion(views: readonly SettingView[]): boolean {
  return valueOf(views, "workspace.agentsRegion") !== false;
}

type CloseBehavior = "quit" | "tray";
export type EffectiveCloseBehavior = "quit" | "tray" | "minimize";
export type MinimizeBehavior = "taskbar" | "tray";

/** The chosen Close button behaviour (`workspace.closeButton`). Defaults to `"tray"` (spec 10-R11). */
export function readCloseBehavior(views: readonly SettingView[]): CloseBehavior {
  return valueOf(views, "workspace.closeButton") === "quit" ? "quit" : "tray";
}

/** The chosen Minimize button behaviour (`workspace.minimizeButton`). */
export function readMinimizeBehavior(views: readonly SettingView[]): MinimizeBehavior {
  return valueOf(views, "workspace.minimizeButton") === "tray" ? "tray" : "taskbar";
}

/**
 * What Close does in effect: honors `workspace.closeButton`, falling back to
 * `"minimize"` when `"tray"` is chosen on a desktop without a system tray
 * (such as Linux without a StatusNotifier host).
 */
export function effectiveCloseBehavior(
  views: readonly SettingView[],
  trayAvailable = true,
): EffectiveCloseBehavior {
  const chosen = readCloseBehavior(views);
  if (chosen === "quit") return "quit";
  return trayAvailable ? "tray" : "minimize";
}

/**
 * What Minimize does in effect: falls back to `"taskbar"` when no system tray
 * is available.
 */
export function effectiveMinimizeBehavior(
  views: readonly SettingView[],
  trayAvailable = true,
): MinimizeBehavior {
  const chosen = readMinimizeBehavior(views);
  return chosen === "tray" && trayAvailable ? "tray" : "taskbar";
}
