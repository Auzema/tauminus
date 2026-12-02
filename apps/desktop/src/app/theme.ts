// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

export type ThemePreference = "system" | "light" | "dark";

/**
 * Applies the preference as a class on the root element. `system` removes
 * both classes and lets the `prefers-color-scheme` media query decide. The
 * preference itself lives in the settings store (`appearance.theme`).
 */
export function applyTheme(root: HTMLElement, theme: ThemePreference): void {
  root.classList.toggle("light", theme === "light");
  root.classList.toggle("dark", theme === "dark");
}
