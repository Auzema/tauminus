// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Accessible-name checks that run on rendered DOM, so a test (or a dev
// overlay) can fail on a control a screen reader cannot name.

/** Buttons with neither visible text nor an accessible name, such as an icon-only button without aria-label. */
export function unnamedButtons(root: ParentNode): HTMLElement[] {
  return Array.from(
    root.querySelectorAll<HTMLElement>("button,[role='button'],[role='switch']"),
  ).filter((el) => {
    const named =
      el.getAttribute("aria-label")?.trim() ||
      el.getAttribute("aria-labelledby") ||
      el.getAttribute("title")?.trim();
    if (named) return false;
    // aria-hidden content such as a decorative icon is not text.
    const text = Array.from(el.childNodes)
      .map((n) =>
        n instanceof Element && n.closest("[aria-hidden='true']") ? "" : (n.textContent ?? ""),
      )
      .join("")
      .trim();
    return text === "";
  });
}

/**
 * The attribute text of the JSX element that opens at `start` (just after its
 * tag name): everything up to the `>` or `/>` that closes the opening tag, with
 * braces, strings and template literals skipped so a `>` inside `icon={<X />}`
 * or `onClick={() => f()}` does not end it.
 */
function openingTagAttributes(source: string, start: number): string {
  let depth = 0;
  let quote = "";
  for (let i = start; i < source.length; i += 1) {
    const ch = source.charAt(i);
    if (quote) {
      if (ch === "\\") i += 1;
      else if (ch === quote) quote = "";
    } else if (ch === '"' || ch === "'" || ch === "`") {
      quote = ch;
    } else if (ch === "{") {
      depth += 1;
    } else if (ch === "}") {
      depth -= 1;
    } else if (ch === ">" && depth === 0) {
      return source.slice(start, i);
    }
  }
  return source.slice(start);
}

/**
 * Source-level check for the same rule: every `<IconButton` element in `source`
 * has a `label` attribute. Returns the 1-based line of each one without.
 */
export function iconButtonsWithoutLabel(source: string): number[] {
  const lines: number[] = [];
  for (const match of source.matchAll(/<IconButton(?![\w.])/gu)) {
    const attrs = openingTagAttributes(source, match.index + match[0].length);
    // A top-level label attribute, not one inside a nested element or a string.
    const top = attrs.replaceAll(/\{(?:[^{}]|\{(?:[^{}]|\{[^{}]*\})*\})*\}/gu, (expression) =>
      /^\{\s*(?:"\s*"|'\s*'|`\s*`|null|undefined)\s*\}$/u.test(expression) ? '""' : "{}",
    );
    if (!/(?:^|\s)label\s*=\s*(?:"[^"]*[^"\s][^"]*"|'[^']*[^'\s][^']*'|\{\})/u.test(top)) {
      lines.push(source.slice(0, match.index).split("\n").length);
    }
  }
  return lines;
}
