// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { useState } from "react";
import { expect, it, vi } from "vitest";
import { cdp, page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import { PhoneAgentRow } from "./PhoneAgentRow.tsx";

async function setup(allowCancel = true) {
  const open = vi.fn<() => void>();
  const read = vi.fn<() => void>();
  const cancel = vi.fn<() => void>();
  const readItem = { label: "Mark as read", run: read };
  const cancelItem = allowCancel
    ? { label: "Cancel task", danger: true, run: cancel }
    : { label: "Cancel task", reason: "Agent status is unknown" };
  function Row() {
    const [sheetOpen, setSheetOpen] = useState(false);
    return (
      <PhoneAgentRow
        session="Build"
        sheetOpen={sheetOpen}
        onSheetChange={setSheetOpen}
        items={[
          { label: "Open", run: open },
          readItem,
          { label: "Session info", reason: "Open the session first" },
          "sep",
          cancelItem,
        ]}
        read={readItem}
        readSwipeLabel="Read"
        cancel={cancelItem}
      >
        <button type="button" onClick={open}>
          Build session
        </button>
      </PhoneAgentRow>
    );
  }
  await render(
    <ul style={{ width: 320 }}>
      <Row />
    </ul>,
  );
  const row = page.getByRole("button", { name: "Build session" });
  const rect = row.element().getBoundingClientRect();
  const x = rect.x + rect.width / 2;
  const y = rect.y + rect.height / 2;
  const mouse = cdp();
  const down = () =>
    mouse.send("Input.dispatchMouseEvent", {
      type: "mousePressed",
      x,
      y,
      button: "left",
      buttons: 1,
      clickCount: 1,
    });
  const move = (dx: number, dy: number) =>
    mouse.send("Input.dispatchMouseEvent", {
      type: "mouseMoved",
      x: x + dx,
      y: y + dy,
      buttons: 1,
    });
  const up = (dx = 0, dy = 0) =>
    mouse.send("Input.dispatchMouseEvent", {
      type: "mouseReleased",
      x: x + dx,
      y: y + dy,
      button: "left",
      clickCount: 1,
    });
  async function swipe(dx: number, dy = 0) {
    await down();
    await move(dx, dy);
    await up(dx, dy);
  }
  return { row, open, read, cancel, down, move, up, swipe };
}

it("fires enabled actions only past half their 84px reveal and suppresses the row tap", async () => {
  const { swipe, read, cancel, open } = await setup();
  await swipe(42);
  await swipe(-42);
  expect(read).not.toHaveBeenCalled();
  expect(cancel).not.toHaveBeenCalled();
  await swipe(43);
  await swipe(-43);
  expect(read).toHaveBeenCalledOnce();
  expect(cancel).toHaveBeenCalledOnce();
  expect(open).not.toHaveBeenCalled();
});

it("yields to a vertical scroll of 10px and ignores an unavailable swipe", async () => {
  const { down, move, up, swipe, read, cancel, open } = await setup(false);
  await down();
  await move(16, 0);
  await move(36, 10);
  await up(60, 10);
  expect(open).not.toHaveBeenCalled();
  await swipe(-60);
  expect(read).not.toHaveBeenCalled();
  expect(cancel).not.toHaveBeenCalled();
  expect(open).not.toHaveBeenCalled();
});

it("shows the destructive color on both Cancel actions when the legacy alias is absent", async () => {
  await render(<style>{"body { --danger: initial; --tm-red: rgb(171, 49, 92); }"}</style>);
  const { down, move, up, cancel } = await setup();
  await down();
  await move(-24, 0);
  const swipe = page.getByText("Cancel", { exact: true });
  await expect.element(swipe).toBeVisible();
  expect(getComputedStyle(swipe.element()).color).toBe("rgb(171, 49, 92)");
  await up(-24);
  expect(cancel).not.toHaveBeenCalled();

  await page.getByRole("button", { name: "Actions for Build" }).click();
  const action = page.getByRole("dialog").getByRole("button", { name: "Cancel task" });
  await expect.element(action).toBeVisible();
  expect(getComputedStyle(action.element()).color).toBe("rgb(171, 49, 92)");
});

it("opens the same sheet by long press and the visible button, and keeps a tap separate", async () => {
  const { row, down, up, open } = await setup(false);
  const sheet = page.getByRole("dialog", { name: "Actions for Build" });
  await row.click();
  expect(open).toHaveBeenCalledOnce();
  expect(sheet.elements()).toHaveLength(0);
  await down();
  await expect.element(sheet).toBeVisible();
  await up();
  expect(open).toHaveBeenCalledOnce();
  await expect.element(sheet.getByText("Open the session first")).toBeVisible();
  await expect
    .element(sheet.getByRole("button", { name: /Cancel task/ }))
    .toHaveAttribute("aria-disabled", "true");
  await sheet.getByRole("button", { name: "Close" }).click();
  await page.getByRole("button", { name: "Actions for Build" }).click();
  await expect.element(sheet).toBeVisible();
  await sheet.getByRole("button", { name: "Open", exact: true }).click();
  expect(open).toHaveBeenCalledTimes(2);
  expect(sheet.elements()).toHaveLength(0);
});

it("keeps keyboard-opened sheet controls clear of landscape cutouts", async () => {
  const device = cdp();
  try {
    await page.viewport(844, 390);
    await device.send("Emulation.setSafeAreaInsetsOverride", { insets: { left: 47, right: 47 } });
    await setup();
    const actions = page.getByRole("button", { name: "Actions for Build" });
    actions.element().focus();
    await userEvent.keyboard("{Enter}");
    const sheet = page.getByRole("dialog", { name: "Actions for Build" });
    await expect.element(sheet).toBeVisible();
    const close = sheet.getByRole("button", { name: "Close" }).element().getBoundingClientRect();
    const item = sheet.getByText("Open", { exact: true }).element().getBoundingClientRect();
    expect(close.right).toBeLessThanOrEqual(window.innerWidth - 47);
    expect(item.left).toBeGreaterThanOrEqual(47);
  } finally {
    await device.send("Emulation.setSafeAreaInsetsOverride", { insets: {} });
    await page.viewport(1200, 760);
  }
});
