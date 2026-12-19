// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Page } from "@playwright/test";
import { bootScenario } from "./fixtures/index.ts";
import { frame } from "./pages/index.ts";

async function forwardService(page: Page) {
  await bootScenario(page, "ten-hosts");
  await frame(page).host("dev-box").press("ArrowRight");
  await frame(page).project("cloudops-copilot").click();
  await page.getByRole("tab", { name: "Ports", exact: true }).click();
  const services = page.getByRole("region", { name: "Project services" });
  await expect(services.getByText("No services declared")).toHaveCSS("text-align", "center");
  await expect(services.getByRole("button", { name: "Add forward" })).toHaveCSS("height", "34px");
  await services.getByRole("button", { name: "Scan ports" }).click();
  const listeners = services.getByRole("list", { name: "Listening ports" });
  await listeners.getByRole("button", { name: "Forward" }).click();
  await expect(listeners.getByRole("button", { name: "Added" })).toBeDisabled();
  await expect(services.getByText("Forwarding", { exact: true })).toBeVisible();
  return { services, listeners };
}

for (const width of [248, 200, 360]) {
  test(`keeps the listening address on one line in a ${width} px Inspector`, async ({ page }) => {
    await page.addInitScript((dockWidth) => {
      sessionStorage.setItem("e2e.tauminus.inspector", JSON.stringify({ width: dockWidth }));
    }, width);
    const { listeners } = await forwardService(page);
    await expect(page.getByRole("separator", { name: "Resize Inspector" })).toHaveAttribute(
      "aria-valuenow",
      String(width),
    );
    const row = listeners.getByRole("listitem").filter({ hasText: "dev server" });
    await expect(row).toContainText("127.0.0.1:3000");
    // The text is unchanged even if the last digit wraps onto its own line.
    const lines = await row.evaluate(async (item) => {
      await document.fonts.ready;
      const walker = document.createTreeWalker(item, NodeFilter.SHOW_TEXT);
      while (walker.nextNode()) {
        if (walker.currentNode.textContent !== "127.0.0.1:3000") continue;
        const range = document.createRange();
        range.selectNodeContents(walker.currentNode);
        return range.getClientRects().length;
      }
      throw new Error("Listening address not found");
    });
    expect(lines).toBe(1);
  });
}

test("keeps the preview close notice accurate after Stop in Ports", async ({ page }) => {
  const { services } = await forwardService(page);
  const open = services.getByRole("button", { name: "Open preview" });
  const close = page.getByRole("button", { name: "Close Web preview", exact: true });
  const notifications = page.getByRole("region", { name: "Notifications" });
  const notice = notifications.getByRole("status");
  const tunnel = frame(page).statusBar.getByRole("button", { name: "1 tunnel" });

  await open.click();
  await expect(page.getByRole("textbox", { name: "Preview address" })).toBeEditable();
  await close.click();
  await expect(notice).toBeVisible();
  await expect(tunnel).toBeVisible();
  await services.getByRole("button", { name: "Stop", exact: true }).click();
  await expect(services.getByText("Stopped", { exact: true })).toBeVisible();
  await expect(tunnel).toHaveCount(0);
  await expect(notice).toHaveText("Preview closed without stopping the tunnel.");
  await notice.getByRole("button", { name: "Dismiss" }).click();

  await open.click();
  await expect(page.getByText("Tunnel not running", { exact: true })).toBeVisible();
  await close.click();
  await expect(notice).toHaveText("Preview closed.");
});

test("closing all tabs leaves the tunnel under Ports control", async ({ page }) => {
  const { services } = await forwardService(page);
  await services.getByRole("button", { name: "Open preview" }).click();
  await expect(page.getByRole("textbox", { name: "Preview address" })).toBeEditable();
  await page.getByRole("tab", { name: "Web preview", exact: true }).press("Shift+F10");
  await page.getByRole("menuitem", { name: "Close All Tabs" }).click();
  await expect(page.getByRole("tab", { name: "Web preview", exact: true })).toHaveCount(0);
  const notice = page.getByRole("region", { name: "Notifications" }).getByRole("status");
  await expect(notice).toBeVisible();
  await services.getByRole("button", { name: "Stop", exact: true }).click();
  await expect(services.getByText("Stopped", { exact: true })).toBeVisible();
  await expect(notice).toHaveText("Closing previews did not stop any tunnels.");
});
