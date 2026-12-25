// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ITerminalOptions } from "@xterm/xterm";

import { type SettingView, settingFromSpec, typographyStep } from "@/ipc/index.ts";

/** What the Terminal settings say about one terminal, resolved for its host. */
export interface TerminalConfig {
  /** A family from the setting's list; the stack adds the fallbacks. */
  font: string;
  size: number;
  weight: number;
  boldWeight: number;
  lineHeight: number;
  spacing: number;
  scrollSpeed: number;
  ligatures: boolean;
  scheme: "follow" | "contrast";
  cursor: "block" | "bar" | "underline";
  cursorBlink: boolean;
  /** Fixed when the pane's session starts. */
  scrollback: number;
  copyOnSelect: boolean;
  paste: "ask" | "always";
  clipboard: "deny" | "write" | "both";
  bell: "visual" | "sound" | "off";
  /** Fixed when the pane's session starts. */
  historySuggestions: boolean;
  shellIntegration: boolean;
}

/** The values a terminal had before these settings existed. */
export const DEFAULT_TERMINAL_CONFIG: TerminalConfig = {
  font: "JetBrains Mono",
  size: 13,
  weight: 400,
  boldWeight: 700,
  lineHeight: 1,
  spacing: 0,
  scrollSpeed: 1,
  ligatures: false,
  scheme: "follow",
  cursor: "block",
  cursorBlink: true,
  scrollback: 10_000,
  copyOnSelect: false,
  paste: "ask",
  clipboard: "deny",
  bell: "visual",
  historySuggestions: true,
  shellIntegration: true,
};

/**
 * The setting ids `readTerminalConfig` reads: the registered readers of the
 * Terminal group (EPIC decision D9). A test fails for a definition of the
 * group that is missing here.
 */
export const TERMINAL_READS = [
  "terminal.font",
  "terminal.size",
  "terminal.weight",
  "terminal.boldWeight",
  "terminal.lineHeight",
  "terminal.spacing",
  "terminal.scrollSpeed",
  "terminal.ligatures",
  "terminal.scheme",
  "terminal.cursor",
  "terminal.cursorBlink",
  "terminal.scrollback",
  "terminal.copyOnSelect",
  "terminal.paste",
  "terminal.clipboard",
  "terminal.bell",
  "terminal.historySuggestions",
  "terminal.shellIntegration",
] as const;

/** Of the same group, but read by the backend when it starts a session. */
export const SESSION_READS = ["terminal.keptHistoryMiB"] as const;

/** Where the terminal limits are, as the backend registry has them. */
const SIZE_RANGE = { min: 10, max: 20 } as const;
const SCROLLBACK_RANGE = { min: 1_000, max: 100_000 } as const;

export function validFont(family: unknown): family is string {
  return (
    typeof family === "string" &&
    family.trim() === family &&
    /^[\p{Alphabetic}\p{N} ._+()-]+$/u.test(family) &&
    new TextEncoder().encode(family).length <= 128
  );
}

export const FONTS = ["JetBrains Mono", "Cascadia Code", "Fira Code", "Consolas"] as const;

function pick<T extends string>(value: unknown, allowed: readonly T[], fallback: T): T {
  return allowed.find((a) => a === value) ?? fallback;
}

function whole(value: unknown, min: number, max: number, fallback: number): number {
  return typeof value === "number" && Number.isInteger(value)
    ? Math.min(max, Math.max(min, value))
    : fallback;
}

function flag(value: unknown, fallback: boolean): boolean {
  return typeof value === "boolean" ? value : fallback;
}

/**
 * Reads the Terminal settings from a scope's list: the value the store holds,
 * or the default for one it does not hold or one outside its range. O(d) for
 * d settings in the list.
 */
export function readTerminalConfig(views: readonly SettingView[]): TerminalConfig {
  const value = (id: string) => {
    const view = views.find((v) => v.id === id);
    return view ? settingFromSpec(view.value) : undefined;
  };
  const metric = (id: string, min: number, max: number, fallback: number) => {
    const n = value(id);
    return typeof n === "number" && n >= min && n <= max && n % (typographyStep(id) ?? 1) === 0
      ? n
      : fallback;
  };
  const font = value("terminal.font");
  const d = DEFAULT_TERMINAL_CONFIG;
  return {
    font: validFont(font) ? font : d.font,
    size: whole(value("terminal.size"), SIZE_RANGE.min, SIZE_RANGE.max, d.size),
    weight: metric("terminal.weight", 100, 900, d.weight),
    boldWeight: metric("terminal.boldWeight", 100, 900, d.boldWeight),
    lineHeight: metric("terminal.lineHeight", 100, 200, d.lineHeight * 100) / 100,
    spacing: metric("terminal.spacing", 0, 6, d.spacing),
    scrollSpeed: metric("terminal.scrollSpeed", 25, 300, d.scrollSpeed * 100) / 100,
    ligatures: flag(value("terminal.ligatures"), d.ligatures),
    scheme: pick(value("terminal.scheme"), ["follow", "contrast"], d.scheme),
    cursor: pick(value("terminal.cursor"), ["block", "bar", "underline"], d.cursor),
    cursorBlink: flag(value("terminal.cursorBlink"), d.cursorBlink),
    scrollback: whole(
      value("terminal.scrollback"),
      SCROLLBACK_RANGE.min,
      SCROLLBACK_RANGE.max,
      d.scrollback,
    ),
    copyOnSelect: flag(value("terminal.copyOnSelect"), d.copyOnSelect),
    paste: pick(value("terminal.paste"), ["ask", "always"], d.paste),
    clipboard: pick(value("terminal.clipboard"), ["deny", "write", "both"], d.clipboard),
    bell: pick(value("terminal.bell"), ["visual", "sound", "off"], d.bell),
    historySuggestions: flag(value("terminal.historySuggestions"), d.historySuggestions),
    shellIntegration: flag(value("terminal.shellIntegration"), d.shellIntegration),
  };
}

/** The stack the font setting asks for: the family, then what shipped before. */
const FALLBACK_STACK =
  '"JetBrains Mono Variable", "JetBrains Mono", "Cascadia Code", "SF Mono", Menlo, Consolas, "DejaVu Sans Mono", monospace';

export function fontStack(family: string): string {
  return family === DEFAULT_TERMINAL_CONFIG.font
    ? FALLBACK_STACK
    : `"${family}", ${FALLBACK_STACK}`;
}

/** Where a terminal reads its settings, and hears that they changed. */
export interface ConfigFeed {
  current(): TerminalConfig;
  /** Calls `listener` after the settings of this terminal's host changed. */
  subscribe(listener: () => void): () => void;
}

/** A feed that never changes: tests and a window without the settings store. */
export function fixedFeed(config: TerminalConfig = DEFAULT_TERMINAL_CONFIG): ConfigFeed {
  return { current: () => config, subscribe: () => () => {} };
}

/** The xterm.js options a config sets at start. */
export function startOptions(config: TerminalConfig): ITerminalOptions {
  return {
    cursorBlink: config.cursorBlink,
    cursorStyle: config.cursor,
    fontFamily: fontStack(config.font),
    fontSize: config.size,
    fontWeight: config.weight,
    fontWeightBold: config.boldWeight,
    lineHeight: config.lineHeight,
    letterSpacing: config.spacing,
    scrollSensitivity: config.scrollSpeed,
    scrollback: config.scrollback,
    minimumContrastRatio: config.scheme === "contrast" ? 7 : 1,
  };
}

/**
 * `next` as a terminal takes it. The scrollback and the shell integration
 * belong to a session: once the pane started it, they stay what they were
 * (spec 22.2-R5, "in new sessions"). O(1).
 */
export function takeConfig(
  prev: TerminalConfig,
  next: TerminalConfig,
  started: boolean,
): TerminalConfig {
  return started
    ? { ...next, scrollback: prev.scrollback, shellIntegration: prev.shellIntegration }
    : next;
}

/** What a change of settings does to a running terminal. */
interface ConfigPlan {
  /** Options to set; empty when nothing a terminal shows changed. */
  options: ITerminalOptions;
  /** The cell size may have changed: fit once and tell the session. */
  refit: boolean;
  /** Ligatures turned on: only the DOM renderer draws them. */
  domRenderer: boolean;
}

/**
 * What to do when the settings go from `prev` to `next`. The options that
 * change cell size are set together so one fit follows them, which sends the
 * session one resize however many of them changed. O(1).
 */
export function planConfig(prev: TerminalConfig, next: TerminalConfig): ConfigPlan {
  const options: ITerminalOptions = {};
  let refit = false;
  if (prev.font !== next.font) {
    options.fontFamily = fontStack(next.font);
    refit = true;
  }
  if (prev.size !== next.size) {
    options.fontSize = next.size;
    refit = true;
  }
  if (prev.weight !== next.weight) {
    options.fontWeight = next.weight;
    refit = true;
  }
  if (prev.boldWeight !== next.boldWeight) {
    options.fontWeightBold = next.boldWeight;
    refit = true;
  }
  if (prev.spacing !== next.spacing) {
    options.letterSpacing = next.spacing;
    refit = true;
  }
  if (prev.scrollSpeed !== next.scrollSpeed) options.scrollSensitivity = next.scrollSpeed;
  if (prev.lineHeight !== next.lineHeight) {
    options.lineHeight = next.lineHeight;
    refit = true;
  }
  if (prev.cursor !== next.cursor) options.cursorStyle = next.cursor;
  if (prev.cursorBlink !== next.cursorBlink) options.cursorBlink = next.cursorBlink;
  if (prev.scheme !== next.scheme) {
    options.minimumContrastRatio = next.scheme === "contrast" ? 7 : 1;
  }
  if (prev.scrollback !== next.scrollback) options.scrollback = next.scrollback;
  return { options, refit, domRenderer: next.ligatures && !prev.ligatures };
}
