// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, type Locator } from "@playwright/test";

/** A full-screen dialog leaves room for the caption of a native window. */
export async function expectPhoneDialogBounds(dialog: Locator, captionBottom = 0) {
  const page = dialog.page();
  const { width, height } = page.viewportSize()!;
  await expect(page.locator(".tm-window-bar")).toHaveCount(captionBottom > 0 ? 1 : 0);
  await expect
    .poll(() => dialog.boundingBox())
    .toEqual({ x: 0, y: captionBottom, width, height: height - captionBottom });
}

/** Compare every action in the current view with and without hover, including hidden ancestors. */
export function findPhoneControlProblems(scope: Locator) {
  return scope.evaluate((root) => {
    const controls = Array.from(
      root.querySelectorAll<HTMLElement>(
        "button, a[href], input:not([type=hidden]), select, textarea, summary, [role=button], [role=tab], [role=option], [role=row][data-row]",
      ),
    );
    // oxlint-disable-next-line unicorn/consistent-function-scoping -- evaluated inside the browser
    const visible = (el: HTMLElement) => {
      if (!el.getClientRects().length || getComputedStyle(el).visibility !== "visible")
        return false;
      for (let p: HTMLElement | null = el; p; p = p.parentElement)
        if (Number(getComputedStyle(p).opacity) === 0) return false;
      return true;
    };
    const shown = controls.filter(visible);
    const reachable = new Set(shown.filter((el) => getComputedStyle(el).pointerEvents !== "none"));
    // oxlint-disable-next-line unicorn/consistent-function-scoping -- evaluated inside the browser
    const name = (el: HTMLElement) =>
      el.getAttribute("aria-label") ?? (el.textContent?.trim() || el.tagName);
    const tooSmall = shown.flatMap((el) => {
      const target = el.matches('input[type="checkbox"],input[type="radio"]')
        ? (el.closest("label") ?? el)
        : el;
      const bounds = target.getBoundingClientRect();
      if (el.matches(".tm-switch")) {
        const hit = getComputedStyle(el, "::before");
        if (Number.parseFloat(hit.width) >= 44 && Number.parseFloat(hit.height) >= 44) return [];
      }
      return bounds.width < 44 || bounds.height < 44 ? [name(el)] : [];
    });
    const selectors = new Map<CSSStyleRule, string>();
    const media = new Map<CSSMediaRule, string>();
    const apply = (rules: CSSRuleList) => {
      for (const rule of rules) {
        if (rule instanceof CSSMediaRule) {
          const original = rule.media.mediaText;
          const forced = original.replace(
            /\(\s*(?:any-)?hover\s*(?::\s*(hover|none)\s*)?\)/giu,
            (_, value: string | undefined) =>
              value?.toLowerCase() === "none" ? "(width < 0px)" : "(width >= 0px)",
          );
          if (original !== forced) {
            media.set(rule, original);
            rule.media.mediaText = forced;
          }
        }
        if (rule instanceof CSSStyleRule) {
          const original = rule.selectorText;
          // Match every element with the specificity of :hover. Escaped utility class names stay intact.
          const forced = original.replace(/(?<!\\):hover\b/giu, ":is(:root, *)");
          if (original !== forced) {
            selectors.set(rule, original);
            rule.selectorText = forced;
          }
        }
        if (rule instanceof CSSGroupingRule || rule instanceof CSSStyleRule) apply(rule.cssRules);
      }
    };
    try {
      for (const sheet of document.styleSheets) apply(sheet.cssRules);
      return {
        tooSmall,
        hoverOnly: controls
          .filter(
            (el) =>
              !reachable.has(el) && visible(el) && getComputedStyle(el).pointerEvents !== "none",
          )
          .map(name),
      };
    } finally {
      for (const [rule, selector] of selectors) rule.selectorText = selector;
      for (const [rule, condition] of media) rule.media.mediaText = condition;
    }
  });
}

export async function auditPhoneControls(scope: Locator) {
  expect(await findPhoneControlProblems(scope)).toEqual({ tooSmall: [], hoverOnly: [] });
}
