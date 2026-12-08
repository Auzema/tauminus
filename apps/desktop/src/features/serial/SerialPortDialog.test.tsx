// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import type { SerialSpec } from "@/ipc/index.ts";
import { SerialPortDialog } from "./SerialPortDialog.tsx";

const ports = async () => ({
  ports: [{ path: "COM1", description: "Console" }],
  baudRates: [299, 300, 115200, 2000000, 2000001],
});

it("offers only supported line speeds from 300 to 2,000,000 baud", async () => {
  const open = vi.fn<(port: SerialSpec) => void>();
  const page = await render(
    <SerialPortDialog client={{ ports }} onOpen={open} onClose={() => {}} />,
  );
  const speed = page.getByRole("combobox", { name: "Speed (baud)" });
  await expect.element(page.getByRole("combobox", { name: "Port" })).toHaveValue("COM1");
  expect(Array.from(speed.element().querySelectorAll("option"), (o) => o.value)).toEqual([
    "300",
    "115200",
    "2000000",
  ]);
  await speed.selectOptions("300");
  await page.getByRole("button", { name: "Open", exact: true }).click();
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ path: "COM1", baud: 300 }));
  await speed.selectOptions("2000000");
  await page.getByRole("button", { name: "Open", exact: true }).click();
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ path: "COM1", baud: 2000000 }));
});
