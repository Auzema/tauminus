// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { assert, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { type Locator, page, userEvent } from "vitest/browser";
import type { LocalDeviceViewClient, LocalDeviceViewTarget } from "@/ipc/device-view.ts";
import { DeviceViewDialog } from "./DeviceViewDialog.tsx";
import { SessionCommandError } from "@/ipc/sessions.ts";

const android: LocalDeviceViewTarget = { platform: "android", id: "emulator-5554", name: "Pixel" };
const ios: LocalDeviceViewTarget = { platform: "ios", id: "sim-1", name: "iPhone" };
const pixel =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

it("captures only the chosen device and ignores a late frame from a previous selection", async () => {
  let finishAndroid!: (frame: string) => void;
  const capture = vi.fn<LocalDeviceViewClient["capture"]>((target) =>
    target.platform === "ios"
      ? Promise.resolve(pixel)
      : new Promise((resolve) => {
          finishAndroid = resolve;
        }),
  );
  const client: LocalDeviceViewClient = { list: async () => [android, ios], capture };
  const view = await render(<DeviceViewDialog client={client} onClose={() => {}} />);
  const picker = view.getByRole("button", { name: "Running device" });
  await picker.click();
  await expect.element(page.getByRole("option", { name: /Pixel/ })).toBeVisible();
  expect(capture).not.toHaveBeenCalled();
  await page.getByRole("option", { name: /Pixel/ }).click();
  await vi.waitFor(() => expect(capture).toHaveBeenCalledWith(android));
  await choose(picker, "ios:sim-1");
  const image = view.getByRole("img", { name: "Screen of iPhone" });
  await expect.element(image).toHaveAttribute("src", "data:image/png;base64," + pixel);
  const screen = image.element();
  assert(screen instanceof HTMLImageElement);
  await screen.decode();
  expect([screen.naturalWidth, screen.naturalHeight]).toEqual([1, 1]);
  finishAndroid("stale");
  await expect.element(image).toHaveAttribute("src", "data:image/png;base64," + pixel);
  await view.getByRole("button", { name: "Refresh devices" }).click();
  await expect.element(picker).toHaveAttribute("data-value", "");
  expect(document.querySelector("img")).toBeNull();
});

it("recovers a busy selection automatically and offers retry for unreadable screen bytes", async () => {
  const capture = vi
    .fn<LocalDeviceViewClient["capture"]>()
    .mockRejectedValueOnce(new SessionCommandError({ code: "busy", message: "Capture busy" }))
    .mockResolvedValueOnce("YnJva2Vu")
    .mockResolvedValue(pixel);
  const view = await render(
    <DeviceViewDialog client={{ list: async () => [android], capture }} onClose={() => {}} />,
  );
  await choose(view.getByRole("button", { name: "Running device" }), "android:emulator-5554");
  await expect
    .element(view.getByText("The emulator returned an unreadable screen image.", { exact: true }))
    .toBeVisible();
  await view.getByRole("button", { name: "Retry capture" }).click();
  const image = view.getByRole("img", { name: "Screen of Pixel" });
  await expect.element(image).toBeVisible();
  const screen = image.element();
  assert(screen instanceof HTMLImageElement);
  await screen.decode();
  expect(screen.naturalWidth).toBe(1);
  expect(capture).toHaveBeenCalledTimes(3);
});

it("handles an empty inventory, rescans, and can retry a failed capture", async () => {
  const list = vi
    .fn<LocalDeviceViewClient["list"]>()
    .mockResolvedValueOnce([])
    .mockResolvedValue([android]);
  const capture = vi
    .fn<LocalDeviceViewClient["capture"]>()
    .mockRejectedValueOnce(new Error("Emulator disconnected"))
    .mockResolvedValue(pixel);
  const view = await render(<DeviceViewDialog client={{ list, capture }} onClose={() => {}} />);
  await expect.element(view.getByText(/No running emulator found/)).toBeVisible();
  await view.getByRole("button", { name: "Refresh devices" }).click();
  await choose(view.getByRole("button", { name: "Running device" }), "android:emulator-5554");
  await expect.element(view.getByText("Emulator disconnected", { exact: true })).toBeVisible();
  await view.getByRole("button", { name: "Retry capture" }).click();
  await expect
    .element(view.getByRole("img", { name: "Screen of Pixel" }))
    .toHaveAttribute("src", "data:image/png;base64," + pixel);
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
