// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, expect, it } from "vitest";
import { render } from "vitest-browser-react";

import { AppearancePreview } from "./AppearancePreview.tsx";

afterEach(() => document.documentElement.classList.remove("dark", "light"));

it("names the theme it shows and follows a change of theme live", async () => {
  document.documentElement.classList.add("dark");
  const view = await render(<AppearancePreview />);
  const caption = view.getByText(/^Applies live:/u);
  await expect.element(caption).toHaveTextContent("Applies live: Dark");
  document.documentElement.classList.replace("dark", "light");
  await expect.element(caption).toHaveTextContent("Applies live: Light");
  document.documentElement.classList.remove("light");
  const os = matchMedia("(prefers-color-scheme: dark)").matches ? "Dark" : "Light";
  await expect.element(caption).toHaveTextContent(`Applies live: ${os} from System`);
});
