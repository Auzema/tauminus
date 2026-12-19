// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, test } from "vitest";
import { render } from "vitest-browser-react";
import { FileIcon } from "./FileIcon.tsx";
import { resetTheme, setTheme, THEMES } from "./test-support.tsx";

afterEach(resetTheme);

test.each(THEMES)("a file mark keeps its size and tint on a selected row in %s", async (theme) => {
  setTheme(theme);
  await render(
    <div style={{ display: "flex", color: "var(--tm-git-ignored)" }}>
      <FileIcon name="App.test.tsx" />
      <span data-testid="tint" style={{ color: "var(--tm-fi-ts)" }} />
    </div>,
  );
  const icon = document.querySelector<HTMLElement>('[data-file-icon="typescript-test"]')!;
  const tint = document.querySelector<HTMLElement>('[data-testid="tint"]')!;
  expect(icon.getBoundingClientRect()).toMatchObject({ width: 16, height: 16 });
  expect(getComputedStyle(icon).backgroundColor).toBe(getComputedStyle(tint).color);
  expect(getComputedStyle(icon).maskImage).toContain("/file-icons/typescript-test.svg");
  const image = new Image();
  image.src = "/file-icons/typescript-test.svg";
  await image.decode();
  expect(image.naturalWidth).toBe(16);
});
