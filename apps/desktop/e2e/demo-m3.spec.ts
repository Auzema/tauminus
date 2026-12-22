// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { observedAt } from "../src/features/hosts/host-status.ts";
import type { FakeLinkFixture } from "../src/ipc/fake-host-links.ts";
import { frame } from "./pages/index.ts";

test("M3 demo adds a host and keeps its selected terminal through a 30-second outage", async ({
  page,
}) => {
  test.slow();
  await page.addInitScript<FakeLinkFixture>(
    (fixture) => {
      window.tauminusLink = fixture;
    },
    { retryAfterMs: 30_000 },
  );
  await page.clock.install();
  await page.goto("/");
  const ui = frame(page);
  await ui.ready();
  await ui.addHostButton.click();
  const wizard = ui.addHostDialog;
  const step = wizard
    .getByRole("list", { name: "Add host steps" })
    .locator('[aria-current="step"]');
  await expect(wizard.getByRole("tab", { name: "Create connection" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await wizard.getByRole("textbox", { name: "Quick connect", exact: true }).fill("dev@auth.test");
  await expect(wizard.getByRole("textbox", { name: "Host name or IP" })).toHaveValue("auth.test");
  await expect(wizard.getByRole("textbox", { name: "User name" })).toHaveValue("dev");
  await wizard.getByRole("textbox", { name: "Name", exact: true }).fill("dev-box");
  await wizard.getByRole("button", { name: "Method", exact: true }).click();
  await page.getByRole("option", { name: "SSH agent" }).click();
  await wizard.getByRole("button", { name: "Connect & check environment" }).click();
  await expect(step).toHaveText("2Verify identity");
  await expect(wizard.getByTestId("host-key-fingerprint")).toHaveText(/^SHA256:/u);
  await wizard.getByRole("button", { name: "Trust and continue" }).click();

  // A successful preflight advances immediately. Back opens its completed report.
  await expect(step).toHaveText("4Choose environment");
  await wizard.getByRole("button", { name: "Back" }).click();
  await expect(step).toHaveText("3Preflight");
  const facts = wizard.getByRole("list", { name: "Preflight results" });
  await expect(facts).toContainText("Shells: bash, zsh (login: bash)");
  await expect(facts).not.toContainText(/tmux|herdr/iu);
  await wizard.getByRole("button", { name: "Continue" }).click();
  await expect(step).toHaveText("4Choose environment");
  await wizard.getByRole("button", { name: "Default shell" }).click();
  await page.getByRole("option", { name: /zsh.*\/usr\/bin\/zsh/u }).click();
  await expect(wizard.getByRole("radio")).toHaveCount(0);
  await wizard.getByRole("button", { name: "Save and review" }).click();
  await expect(step).toHaveText("5Ready");
  await expect(wizard.getByText("/usr/bin/zsh", { exact: true })).toBeVisible();
  await wizard.getByRole("button", { name: "Open dev-box" }).click();
  await expect(wizard).toHaveCount(0);
  await expect(ui.project("Home on dev-box")).toBeVisible();
  await expect(ui.focusedScreen).toContainText("$");
  await ui.terminalInput.focus();
  await ui.run("echo before-cut");
  await expect(ui.focusedScreen).toContainText("before-cut$");

  const host = ui.host("dev-box");
  const hostKey = await host.getAttribute("data-key");
  if (!hostKey?.startsWith("h:")) throw new Error("dev-box has no host key");
  const selected = ui.tabs.and(page.locator('[aria-selected="true"]'));
  const tabId = await selected.getAttribute("data-tab-id");
  const paneId = await ui.focusedPaneId();
  if (!tabId || !paneId) throw new Error("The selected terminal has no tab or pane ID");
  const originalTab = ui.tabs.and(page.locator(`[data-tab-id="${tabId}"]`));

  // Stop the browser clock at the cut so the displayed times can be checked exactly.
  await page.clock.pauseAt(new Date((await page.evaluate(() => Date.now())) + 1000));
  await page.keyboard.type("drop");
  await page.keyboard.press("Enter");
  const cutMs = await page.evaluate(() => Date.now());
  const times = {
    cut: observedAt(cutMs, cutMs),
    retry: observedAt(cutMs + 30_000, cutMs),
  };

  const cached = ui.focusedPane.getByTestId("cached-terminal");
  await expect(cached).toContainText(`Cached at ${times.cut}. Input is locked`);
  const rowStatus = host.locator("[data-status=reconnecting]");
  await expect(rowStatus).toContainText("Reconnecting");
  await expect(rowStatus).toHaveAttribute(
    "data-tip",
    expect.stringContaining(`Reconnecting, attempt 1, next try ${times.retry}`),
  );
  await expect(originalTab).toHaveAttribute("aria-selected", "true");
  expect(await ui.focusedPaneId()).toBe(paneId);
  await expect(ui.focusedScreen).toContainText("before-cut$");
  const tools = page.getByRole("dialog", { name: "Host tools" });
  const openStatus = async () => {
    await ui.sidebar.getByRole("button", { name: "Host tools", exact: true }).click();
    const target = tools.getByRole("button", { name: "Target host", exact: true });
    await target.click();
    await page.getByRole("option", { name: /^dev-box/u }).click();
    await expect(target).toHaveAttribute("data-value", hostKey.slice(2));
  };
  const status = tools.locator('dl[aria-label="Status"]');
  const value = (label: string) => status.getByText(label, { exact: true }).locator("+ dd");
  await openStatus();
  await expect(value("Status")).toContainText("Reconnecting, attempt 1, next try");
  // Host tools includes the date when the last observation was on the previous day.
  await expect(value("Freshness")).toHaveText(/^Cached at (?:\d{4}-\d{2}-\d{2} )?\d{2}:\d{2}$/u);
  await page.keyboard.press("Escape");
  await expect(tools).toHaveCount(0);
  await ui.terminalInput.focus();
  await page.keyboard.type("echo during-outage");
  await page.keyboard.press("Enter");
  await page.clock.fastForward(29_999);
  await expect(rowStatus).toBeVisible();
  await expect(ui.focusedScreen).not.toContainText("during-outage");

  await page.clock.runFor(100);
  await expect(host.locator("[data-status=connected]")).toBeVisible();
  await expect(cached).toBeVisible();
  await ui.terminalInput.focus();
  await page.keyboard.type("echo after-return");
  await page.keyboard.press("Enter");
  await page.clock.runFor(100);
  // The session ended with its connection: the pane stays selected and locked.
  await expect(ui.focusedScreen).not.toContainText("after-return");
  await expect(ui.focusedScreen).toContainText("before-cut$");
  await expect(originalTab).toHaveAttribute("aria-selected", "true");
  expect(await ui.focusedPaneId()).toBe(paneId);
  await page.clock.resume();
  await cached.getByRole("button", { name: "New terminal" }).click();
  await expect(selected).not.toHaveAttribute("data-tab-id", tabId);
  await expect(ui.focusedScreen).toContainText("$");
  await ui.terminalInput.focus();
  await ui.run("echo after-outage");
  await expect(ui.focusedScreen).toContainText("after-outage$");
  await expect(ui.focusedScreen).not.toContainText(/before-cut|during-outage|after-return/u);
  await originalTab.click();
  await expect(ui.focusedScreen).toContainText("before-cut$");

  await openStatus();
  await expect(value("Status")).toHaveText("Connected");
  await expect(value("Freshness")).toHaveText(
    /^Live, read at (?:\d{4}-\d{2}-\d{2} )?\d{2}:\d{2}$/u,
  );
});
