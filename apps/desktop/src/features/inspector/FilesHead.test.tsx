// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { expect, it } from "vitest";
import { render } from "vitest-browser-react";
import { FilesHead } from "./FilesHead.tsx";
import "./inspector.css";

it("ellipsizes a long branch on one line and exposes its full name", async () => {
  const name = Array<string>(20).fill("a".repeat(150)).join("/");
  const view = await render(
    <div style={{ width: 200 }}>
      <FilesHead host="This computer" path="/work" git={{ kind: "branch", name }} status="">
        {null}
      </FilesHead>
    </div>,
  );
  const label = view.getByText(name, { exact: true }).element();
  expect(label.getAttribute("title")).toBe(name);
  expect(getComputedStyle(label).textOverflow).toBe("ellipsis");
  expect(label.scrollWidth).toBeGreaterThan(label.clientWidth);
  const range = document.createRange();
  range.selectNodeContents(label);
  expect(new Set(Array.from(range.getClientRects(), (line) => line.top)).size).toBe(1);
  expect(label.clientWidth).toBeLessThanOrEqual(200);
});
