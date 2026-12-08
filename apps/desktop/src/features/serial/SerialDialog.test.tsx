// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import type { SerialSpec } from "@/ipc/index.ts";
import { SerialDialog } from "./SerialDialog.tsx";

it("opens a typed port from the compact footer and rejects a blank path", async () => {
  const open = vi.fn<(port: SerialSpec) => void>();
  try {
    await page.viewport(390, 844);
    const view = await render(
      <SerialDialog
        client={{ ports: async () => ({ ports: [], baudRates: [115200] }) }}
        onOpen={open}
        onClose={() => {}}
      />,
    );
    const button = view.getByRole("button", { name: "Open", exact: true });
    await expect.element(button).toHaveAttribute("aria-disabled", "true");
    button.element().dispatchEvent(new MouseEvent("click", { bubbles: true }));
    expect(open).not.toHaveBeenCalled();
    await view.getByRole("combobox", { name: /Port/ }).fill(" COM7 ");
    await view.getByRole("button", { name: "Back", exact: true }).click();
    await view.getByRole("button", { name: "Keep editing" }).click();
    await expect.element(view.getByRole("combobox", { name: /Port/ })).toHaveValue(" COM7 ");
    await button.click();
    expect(open).toHaveBeenCalledExactlyOnceWith({
      path: "COM7",
      baud: 115200,
      dataBits: 8,
      parity: "none",
      stopBits: 1,
      flow: "none",
      encoding: "UTF-8",
    });
  } finally {
    await page.viewport(1280, 900);
  }
});
