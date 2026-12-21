// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { InterfaceLanguage } from "@/design/language.ts";
import { applyTheme, type ThemePreference } from "@/app/theme.ts";
import { type SettingValue, type SettingView, settingFromSpec } from "@/ipc/index.ts";

/** The value of setting `id` in `views`, or `undefined` when the store has none. */
export function valueOf(views: readonly SettingView[], id: string): SettingValue | undefined {
  const view = views.find((v) => v.id === id);
  return view ? settingFromSpec(view.value) : undefined;
}

export interface Appearance {
  theme: ThemePreference;
  language: InterfaceLanguage;
  uiFont: string;
  uiSize: number;
  density: "compact" | "default" | "comfortable";
  motion: "system" | "reduce" | "full";
}

function pick<T extends string>(
  value: SettingValue | undefined,
  allowed: readonly T[],
  fallback: T,
): T {
  return allowed.find((a) => a === value) ?? fallback;
}

/** Reads the appearance settings, with the default for a value the store does not hold. */
export function readAppearance(views: readonly SettingView[]): Appearance {
  const size = valueOf(views, "appearance.uiSize");
  const font = valueOf(views, "appearance.uiFont");
  return {
    language: pick(valueOf(views, "appearance.language"), ["en", "vi"], "en"),
    theme: pick(valueOf(views, "appearance.theme"), ["system", "light", "dark"], "system"),
    uiFont: typeof font === "string" && font !== "" ? font : "Geist",
    uiSize:
      typeof size === "number" && Number.isInteger(size) && size >= 11 && size <= 18 ? size : 13,
    density: pick(
      valueOf(views, "appearance.density"),
      ["compact", "default", "comfortable"],
      "default",
    ),
    motion: pick(valueOf(views, "appearance.motion"), ["system", "reduce", "full"], "system"),
  };
}

/** Fonts the app ships or the platform always has. */
const ALWAYS_AVAILABLE: ReadonlySet<string> = new Set(["Geist", "system-ui", "JetBrains Mono"]);

/** What renders when the chosen interface font is missing from the device. */
export const FONT_FALLBACK = "Geist";

/** The `--tm-font-ui` value: the chosen family, then the bundled Geist, then the platform. */
export function fontStack(family: string): string {
  if (family === "system-ui") return 'system-ui, "Geist Variable", sans-serif';
  const first = family === "Geist" ? "" : `"${family}", `;
  return `${first}"Geist Variable", system-ui, sans-serif`;
}

/**
 * True when `family` renders on this device. A family is installed when text
 * set in it measures differently from the same text in each of three generic
 * families, which only happens when the browser found the font. O(1).
 */
export function fontInstalled(family: string): boolean {
  if (ALWAYS_AVAILABLE.has(family)) return true;
  try {
    const ctx = document.createElement("canvas").getContext("2d");
    if (!ctx) return true;
    const sample = "mmmmmmmmmmlliWW 0123";
    return ["monospace", "serif", "sans-serif"].some((base) => {
      ctx.font = `72px ${base}`;
      const plain = ctx.measureText(sample).width;
      ctx.font = `72px "${family}", ${base}`;
      return ctx.measureText(sample).width !== plain;
    });
  } catch {
    // No canvas: assume the font is there rather than warn without evidence.
    return true;
  }
}

/**
 * Writes the appearance to the root element: the theme class, the interface size token,
 * `data-density`, `data-motion` and the interface font token (docs/design.md).
 * Theme System removes both classes so the OS decides. Motion System follows
 * the OS setting at call time, Reduce always reduces, and Full motion writes
 * no attribute. Default density writes no attribute
 * either. O(1).
 */
export function applyAppearance(
  root: HTMLElement,
  appearance: Appearance,
  osReduced: boolean,
): void {
  root.lang = appearance.language;
  applyTheme(root, appearance.theme);
  if (appearance.uiSize === 13) root.style.removeProperty("--tm-fs-md");
  else root.style.setProperty("--tm-fs-md", `${appearance.uiSize}px`);
  setAttr(root, "data-density", appearance.density === "default" ? null : appearance.density);
  const reduced = appearance.motion === "reduce" || (appearance.motion === "system" && osReduced);
  setAttr(root, "data-motion", reduced ? "reduced" : null);
  // `--font-sans` is what the stylesheet's body and utility rules read; `--tm-font-ui` is the token.
  for (const name of ["--tm-font-ui", "--font-sans"]) {
    if (appearance.uiFont === "Geist") root.style.removeProperty(name);
    else root.style.setProperty(name, fontStack(appearance.uiFont));
  }
}

function setAttr(root: HTMLElement, name: string, value: string | null): void {
  if (value === null) root.removeAttribute(name);
  else root.setAttribute(name, value);
}

export function osPrefersReducedMotion(): boolean {
  return typeof matchMedia === "function" && matchMedia("(prefers-reduced-motion: reduce)").matches;
}
