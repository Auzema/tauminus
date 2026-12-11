// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import "@/app/styles.css";
import { type Locator, page as browserPage, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import type { SerialSpec } from "@/ipc/index.ts";
import { SerialPortDialog } from "./SerialPortDialog.tsx";

const ports = async () => ({
  ports: [{ path: "COM1", description: "Console" }],
  baudRates: [299, 300, 115200, 2000000, 2000001],
});

it("keeps the typed port on Escape and discards it on confirmed Cancel", async () => {
  const close = vi.fn<() => void>();
  const page = await render(
    <SerialPortDialog client={{ ports }} onOpen={() => {}} onClose={close} />,
  );
  const port = page.getByRole("combobox", { name: "Port" });
  await expect.element(port).toHaveValue("COM1");
  await port.fill("/dev/ttyACM3");
  await userEvent.keyboard("{Escape}");
  await expect.element(page.getByRole("heading", { name: "Discard unsaved input?" })).toBeVisible();
  expect(close).not.toHaveBeenCalled();
  await page.getByRole("button", { name: "Keep editing" }).click();
  await expect.element(port).toHaveValue("/dev/ttyACM3");
  await page.getByRole("button", { name: "Cancel" }).click();
  expect(close).not.toHaveBeenCalled();
  await page.getByRole("button", { name: "Discard", exact: true }).click();
  expect(close).toHaveBeenCalledOnce();
});

it("keeps early edits across enumeration and refresh and accepts reverted defaults", async () => {
  let finishListing!: (value: Awaited<ReturnType<typeof ports>>) => void;
  const first = new Promise<Awaited<ReturnType<typeof ports>>>((resolve) => {
    finishListing = resolve;
  });
  const refresh = { ports: [{ path: "COM2", description: "Adapter" }], baudRates: [115200] };
  const list = vi.fn<typeof ports>().mockReturnValueOnce(first).mockResolvedValue(refresh);
  const close = vi.fn<() => void>();
  const page = await render(
    <SerialPortDialog client={{ ports: list }} onOpen={() => {}} onClose={close} />,
  );
  const port = page.getByRole("combobox", { name: "Port" });
  await port.fill("COM9");
  finishListing(await ports());
  const attached = page.getByRole("list", { name: "Attached ports" });
  await expect.element(attached.getByText("COM1", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Refresh" }).click();
  await expect.element(attached.getByText("COM2", { exact: true })).toBeVisible();
  await expect.element(port).toHaveValue("COM9");
  await port.fill("COM1");
  const flow = page.getByRole("button", { name: "Flow control" });
  await choose(flow, "hardware");
  await page.getByRole("button", { name: "Close" }).click();
  expect(close).not.toHaveBeenCalled();
  await page.getByRole("button", { name: "Keep editing" }).click();
  await choose(flow, "none");
  await page.getByRole("button", { name: "Cancel" }).click();
  expect(close).toHaveBeenCalledOnce();
});

it("offers only supported line speeds from 300 to 2,000,000 baud", async () => {
  const open = vi.fn<(port: SerialSpec) => void>();
  const page = await render(
    <SerialPortDialog client={{ ports }} onOpen={open} onClose={() => {}} />,
  );
  const speed = page.getByRole("button", { name: "Speed (baud)" });
  await expect.element(page.getByRole("combobox", { name: "Port" })).toHaveValue("COM1");
  await speed.click();
  expect(
    Array.from(document.querySelectorAll('[role="listbox"] [role="option"]'), (o) =>
      o.getAttribute("data-value"),
    ),
  ).toEqual(["300", "115200", "2000000"]);
  await userEvent.keyboard("{Escape}");
  await choose(speed, "300");
  await page.getByRole("button", { name: "Open", exact: true }).click();
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ path: "COM1", baud: 300 }));
  await choose(speed, "2000000");
  await page.getByRole("button", { name: "Open", exact: true }).click();
  expect(open).toHaveBeenLastCalledWith(expect.objectContaining({ path: "COM1", baud: 2000000 }));
});

it("opens a typed port from the compact footer and rejects a blank path", async () => {
  const open = vi.fn<(port: SerialSpec) => void>();
  try {
    await browserPage.viewport(390, 844);
    const view = await render(
      <SerialPortDialog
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
    await browserPage.viewport(1280, 900);
  }
});

/** Picks `value` in an app-drawn Select as a user does: open it, click the option. */
async function choose(trigger: Locator, value: string) {
  await trigger.click();
  const option = await vi.waitFor(() => {
    const found = document.querySelector<HTMLElement>(
      `[role="listbox"] [data-value="${CSS.escape(value)}"]`,
    );
    if (!found) throw new Error(`No option ${value}`);
    return found;
  });
  await userEvent.click(option);
}
