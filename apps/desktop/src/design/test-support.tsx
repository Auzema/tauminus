// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Shared by the primitive tests: the stylesheets a real page loads, and a
// switch for the theme class on the root element.

import { expect } from "vitest";
import { cdp } from "vitest/browser";
import "./tokens.css";
import "./primitives.css";

export const THEMES = ["light", "dark"] as const;
export type Theme = (typeof THEMES)[number];

/** Check the target itself and its hit area before a touch user activates it. */
export function expectPhoneTouchTarget(control: Element): void {
  const name = control.getAttribute("aria-label") ?? control.textContent?.trim();
  expect(control.checkVisibility({ opacityProperty: true, visibilityProperty: true })).toBe(true);
  const { left, top, width, height } = control.getBoundingClientRect();
  expect(width).toBeGreaterThanOrEqual(44);
  expect(height).toBeGreaterThanOrEqual(44);
  for (const x of [left + 1, left + width - 1]) {
    for (const y of [top + 1, top + height - 1]) {
      const hit = document.elementFromPoint(x, y);
      if (!control.contains(hit)) {
        throw new Error(`${name} at ${x},${y} hit ${hit?.tagName}.${hit?.className}`);
      }
    }
  }
}

export async function tapPhoneTouchTarget(control: Element): Promise<void> {
  expectPhoneTouchTarget(control);
  const { left, top, width, height } = control.getBoundingClientRect();
  const browser = cdp();
  await browser.send("Input.dispatchTouchEvent", {
    type: "touchStart",
    touchPoints: [{ x: left + width / 2, y: top + height / 2 }],
  });
  await browser.send("Input.dispatchTouchEvent", { type: "touchEnd", touchPoints: [] });
}

export function setTheme(theme: Theme): void {
  const root = document.documentElement;
  root.classList.remove("light", "dark");
  root.classList.add(theme);
  root.removeAttribute("data-motion");
}

export function resetTheme(): void {
  const root = document.documentElement;
  root.classList.remove("light", "dark");
  root.removeAttribute("data-motion");
}

/** The resolved value of a token on the root, to prove a theme class took effect. */
export function token(name: string): string {
  return getComputedStyle(document.documentElement).getPropertyValue(name).trim();
}

/** An element known to be an HTMLElement, or a failure with a clear message. */
export function html(el: Element | null | undefined): HTMLElement {
  if (!(el instanceof HTMLElement)) throw new Error("expected an HTMLElement");
  return el;
}

/** A value that must be present. */
export function must<T>(value: T | null | undefined): T {
  if (value === null || value === undefined) throw new Error("expected a value");
  return value;
}

/** The tooltip, menu or dialog an assertion looks for, found without a role query that a closed layer would fail. */
export function byRole(role: string): HTMLElement | null {
  return document.body.querySelector<HTMLElement>(`[role="${role}"]`);
}

/**
 * Reads the same value under both theme classes. A theme that fails to apply,
 * or a component that ignores its tokens, gives equal values and fails the
 * assertion that compares them. The theme that was set stays set.
 */
export function across(read: () => string): { light: string; dark: string } {
  const before = document.documentElement.className;
  setTheme("dark");
  const dark = read();
  setTheme("light");
  const light = read();
  document.documentElement.className = before;
  return { light, dark };
}
