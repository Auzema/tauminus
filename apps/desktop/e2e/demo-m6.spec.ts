// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import type { FakeAgents } from "../src/ipc/fake-agents.ts";
import type { FakeGuard } from "../src/ipc/fake-guard.ts";
import { frame, palette } from "./pages/index.ts";

test("M6 keeps the same agent supervised when full access is clicked on prod", async ({ page }) => {
  test.slow();
  const host = { id: "host-1", label: "dev-box", address: "reconnect.test" };
  await page.addInitScript((saved) => {
    globalThis.tauminusSeed = { groups: [], hosts: [saved], projects: [] };
  }, host);
  await page.goto("/", { waitUntil: "domcontentloaded" });
  const ui = frame(page);
  await ui.connectHost(host.label);
  await expect(ui.focusedScreen).toContainText("Welcome to reconnect.test");
  await palette(page).runFromHeader("Check environment on dev-box");
  await ui.newTabButton.click();
  await ui.launcher.getByRole("menuitem", { name: "Codex", exact: true }).click();
  const tab = ui.tabs.filter({ hasText: "Codex" });
  await expect(tab).toHaveAttribute("aria-selected", "true");

  const info = page
    .getByRole("dialog")
    .filter({ has: page.getByRole("radio", { name: "Full access" }) });
  const openInfo = async () => {
    await tab.focus();
    await tab.press("Shift+F10");
    await page
      .getByRole("menu", { name: /^Actions for /u })
      .getByRole("menuitem", { name: "Session info" })
      .click();
  };
  await openInfo();
  const supervised = info.getByRole("radio", { name: "Supervised", exact: true });
  const full = info.getByRole("radio", { name: "Full access", exact: true });
  const launches = () =>
    page.evaluate(async (path) => {
      const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
      return fakeAgents.rows().map(({ key, cli, launchMode }) => ({ key, cli, launchMode }));
    }, "/src/ipc/fake-agents.ts");
  const before = await launches();
  expect(before).toMatchObject([
    { key: { hostId: host.id }, cli: "codex", launchMode: "supervised" },
  ]);
  await expect(supervised).toBeChecked();
  await expect(full).toBeDisabled();
  await expect(full).toHaveAccessibleDescription(
    "This host adapter cannot enforce guard changes on a running full-access agent.",
  );
  await page.keyboard.press("Escape");
  const edit = await ui.editHost(host.label);
  await edit.getByLabel("Tags (comma-separated)").fill("prod");
  await edit.getByRole("button", { name: "Save", exact: true }).click();
  await ui.closeHostTools();

  await openInfo();
  // A locator click waits for enabled controls. Send a pointer click to the visible radio.
  await full.scrollIntoViewIfNeeded();
  const point = await full.evaluate((radio) => {
    const bounds = radio.getBoundingClientRect();
    const x = bounds.x + bounds.width / 2;
    const y = bounds.y + bounds.height / 2;
    if (document.elementFromPoint(x, y) !== radio) throw new Error("Full access radio is obscured");
    return { x, y };
  });
  await page.mouse.click(point.x, point.y);
  await expect(supervised).toBeChecked();
  await expect(full).toBeDisabled();
  await expect(full).not.toBeChecked();
  await expect(full).toHaveAccessibleDescription(
    "dev-box is guarded. Agents can only run supervised here.",
  );
  await page.keyboard.press("Escape");
  await openInfo();
  expect(await launches()).toEqual(before);
  await expect(supervised).toBeChecked();
  await expect(full).not.toBeChecked();
});

test("M6 requires the saved production name and withdraws a changed policy's approval", async ({
  page,
}) => {
  test.slow();
  const host = { id: "host-1", label: "dev-box", address: "guard.test", tags: ["prod"] };
  await page.addInitScript((saved) => {
    globalThis.tauminusSeed = { groups: [], hosts: [saved], projects: [] };
  }, host);
  await page.goto("/", { waitUntil: "domcontentloaded" });
  await page.waitForFunction(() => Boolean(globalThis.tauminusFakeGuard));
  await page.evaluate((saved) => {
    const guard = globalThis.tauminusFakeGuard!;
    guard.setHost(saved.id, { installed: true, confirmName: saved.label });
    guard.startBroker(saved.id);
  }, host);

  const held = page.getByRole("button", { name: "1 held tool call", exact: true });
  const dialog = page.getByRole("dialog", { name: "Review held tool call" });
  const field = dialog.getByRole("textbox", { name: "Type the host name to confirm" });
  const allow = dialog.getByRole("button", { name: "Allow on dev-box" });
  const answers = (): Promise<FakeGuard["answers"]> =>
    page.evaluate(() => globalThis.tauminusFakeGuard!.answers);
  async function request(command: string) {
    const call = await page.evaluate(
      ({ hostId, line }) =>
        globalThis.tauminusFakeGuard!.hold(hostId, {
          agent: "demo-agent",
          cwd: "/demo",
          command: line,
        }),
      { hostId: host.id, line: command },
    );
    await held.click();
    await page
      .getByRole("dialog", { name: "Needs input" })
      .getByRole("button", { name: /demo-agent.*Permission/ })
      .click();
    await expect(dialog.getByText(command, { exact: true })).toBeVisible();
    return call;
  }

  const first = await request("printf approved");
  await field.fill("dev");
  await expect(allow).toBeDisabled();
  expect(await answers()).toEqual([]);
  await field.fill(host.label);
  await allow.click();
  await expect(dialog).toBeHidden();
  const accepted = [
    {
      hostId: host.id,
      run: first.run,
      id: first.id,
      revision: first.revision,
      decision: "allow",
      confirmName: host.label,
    },
  ];
  expect(await answers()).toEqual(accepted);

  await request("printf stale");
  await expect(field).toHaveValue("");
  await field.fill(host.label);
  await expect(allow).toBeEnabled();
  await page.evaluate((id) => globalThis.tauminusFakeGuard!.changePolicy(id), host.id);
  await expect(dialog).toBeHidden();
  await expect(page.getByText("policy changed, ask again", { exact: true })).toBeVisible();
  await expect(held).toBeHidden();
  expect(await answers()).toEqual(accepted);
});
