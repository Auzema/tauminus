// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";
import { render } from "vitest-browser-react";

import { AppearancePreview } from "./AppearancePreview.tsx";

it("shows only interface elements, leaving terminal output to Terminal", async () => {
  const view = await render(<AppearancePreview />);
  const sample = view.getByRole("figure", { name: "Interface preview" });
  for (const text of ["Host", "Project", "Running"]) {
    expect(sample.element().textContent).toContain(text);
  }
  expect(sample.element().querySelector("pre, .xterm")).toBeNull();
});
