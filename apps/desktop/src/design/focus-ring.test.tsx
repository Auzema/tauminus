// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, describe, expect, it } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Sheet } from "./Sheet.tsx";

const root = document.documentElement;

afterEach(() => root.removeAttribute("data-pointer-focus"));

const ring = (el: Element) => getComputedStyle(el).outlineStyle;

describe("the focus ring", () => {
  it("stays off a control a press moved focus to, and comes back with a key", async () => {
    await render(
      <Sheet navigation label="Sidebar" onClose={() => {}}>
        <button type="button">Hosts</button>
        <button type="button" className="tm-icon-btn" aria-label="Collapse all">
          -
        </button>
      </Sheet>,
    );
    const hosts = page.getByRole("button", { name: "Hosts" }).element();
    const collapse = page.getByRole("button", { name: "Collapse all" }).element();
    // A press opened the sheet: its script focus matches :focus-visible in
    // the engine, yet no ring shows, neither the app's nor the engine's own.
    root.toggleAttribute("data-pointer-focus", true);
    for (const el of [hosts, collapse]) {
      if (!(el instanceof HTMLElement)) throw new Error("not a button");
      el.focus();
      expect(el.matches(":focus-visible")).toBe(true);
      expect(ring(el)).toBe("none");
    }
    // The next key clears the mark and the ring follows the keyboard.
    root.removeAttribute("data-pointer-focus");
    await userEvent.keyboard("{Shift>}{Tab}{/Shift}");
    expect(document.activeElement).toBe(hosts);
    expect(ring(hosts)).toBe("solid");
    await userEvent.keyboard("{Tab}");
    expect(ring(collapse)).toBe("solid");
  });

  it("gives the sidebar sheet the Inspector's width and rounded inner corners, both borderless", async () => {
    await render(
      <>
        <Sheet navigation label="Sidebar" onClose={() => {}}>
          <p>tree</p>
        </Sheet>
        <Sheet navigation side="right" label="Inspector" onClose={() => {}}>
          <p>inspector</p>
        </Sheet>
      </>,
    );
    const left = getComputedStyle(page.getByRole("dialog", { name: "Sidebar" }).element());
    const right = getComputedStyle(page.getByRole("dialog", { name: "Inspector" }).element());
    expect(left.borderTopRightRadius).toBe(right.borderTopLeftRadius);
    expect(left.borderBottomRightRadius).toBe(right.borderBottomLeftRadius);
    expect(parseFloat(left.borderTopRightRadius)).toBeGreaterThan(0);
    expect(left.borderTopLeftRadius).toBe("0px");
    expect(left.width).toBe(right.width);
    // Borderless as settled in #1034 and #1036; the sidebar's content lines up with the dock.
    expect(left.borderRightWidth).toBe("0px");
    expect(right.borderLeftWidth).toBe("0px");
    expect(left.paddingTop).toBe("0px");
  });
});
