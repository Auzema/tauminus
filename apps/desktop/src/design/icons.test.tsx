// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "vitest";
import { render } from "vitest-browser-react";

import * as icons from "./icons.tsx";
import { must } from "./test-support.tsx";

test("each registered glyph renders within a decorative 16px SVG", async () => {
  const screen = await render(
    <div data-testid="registry">
      {Object.entries(icons).map(([name, Icon]) => (
        <Icon key={name} />
      ))}
    </div>,
  );
  const glyphs = screen.getByTestId("registry").element().querySelectorAll("svg");
  expect(glyphs).toHaveLength(Object.keys(icons).length);
  for (const glyph of glyphs) {
    expect(glyph.getAttribute("aria-hidden")).toBe("true");
    expect(glyph.getBoundingClientRect().width).toBe(16);
    expect(glyph.getBBox().width).toBeGreaterThan(0);
  }
});

test("named status, phone selection, favorites and panel direction survive the adapter", async () => {
  const screen = await render(
    <div data-testid="icons">
      <icons.Warning role="img" aria-label="Error" aria-hidden={false} weight="fill" size="1em" />
      <icons.Star weight="fill" />
      <icons.Settings weight="bold" />
      <icons.PanelRight />
    </div>,
  );
  const warning = screen.getByRole("img", { name: "Error" }).element();
  expect(warning.getAttribute("width")).toBe("1em");
  expect(must(warning.querySelector("path:nth-child(2)")).getAttribute("stroke")).toBe(
    "var(--tm-bg)",
  );
  const root = screen.getByTestId("icons").element();
  expect(root.querySelector("svg:nth-child(2)")?.getAttribute("fill")).toBe("currentColor");
  expect(root.querySelector("svg:nth-child(3) path")?.getAttribute("stroke-width")).toBe("2.5");
  expect(root.querySelector("svg:nth-child(4) g")?.getAttribute("transform")).toContain(
    "scale(-1 1)",
  );
});

test("collapsed sidebars omit the inner panel and keep the same footprint", async () => {
  const screen = await render(
    <div data-testid="panels">
      <icons.PanelLeft />
      <icons.PanelLeftClosed />
      <icons.PanelRight />
      <icons.PanelRightClosed />
    </div>,
  );
  const panels = Array.from(screen.getByTestId("panels").element().querySelectorAll("svg"));
  expect(panels.map((panel) => panel.querySelector('path[fill="currentColor"]') !== null)).toEqual([
    true,
    false,
    true,
    false,
  ]);
  expect(panels.map((panel) => panel.querySelector("g") !== null)).toEqual([
    false,
    false,
    true,
    true,
  ]);
});
