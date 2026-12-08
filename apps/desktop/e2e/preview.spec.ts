// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { TEN_HOSTS } from "./fixtures/index.ts";
import { frame, palette } from "./pages/index.ts";

test("previews a project service, reuses the tab and leaves its tunnel running", async ({
  page,
  context,
}) => {
  await page.addInitScript((seed) => {
    window.tauminusSeed = seed;
  }, TEN_HOSTS);
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("/");
  const sidebar = frame(page);
  await sidebar.ready();
  await sidebar.host("dev-box").press("ArrowRight");
  await sidebar.project("cloudops-copilot").press("Shift+F10");
  await page.getByRole("menuitem", { name: "New tab…", exact: true }).click();
  await page.getByRole("menuitem", { name: /^Web preview/u }).click();

  const preview = page.getByRole("region", { name: "Web preview for cloudops-copilot" });
  await expect(preview.getByText("No web service for cloudops-copilot")).toBeVisible();
  await preview.getByRole("button", { name: "Add forward" }).click();
  const tools = page.getByRole("dialog", { name: "Host tools" });
  const form = tools.getByRole("form", { name: "New tunnel" });
  await form.getByLabel(/^Name/).fill("Web service");
  await form.getByLabel(/^Listen port/).fill("4310");
  await form.getByLabel(/^Target/).fill("localhost:3000");
  await form.getByRole("button", { name: "Save", exact: true }).click();
  const card = tools.getByRole("listitem", { name: "Web service" });
  await expect(card.getByText("1 tab", { exact: true })).toBeVisible();
  await card.getByRole("button", { name: "Open preview" }).click();
  await preview.getByRole("button", { name: "Start forward" }).click();

  const address = preview.getByRole("textbox", { name: "Preview address" });
  await expect(address).toHaveValue(/^http:\/\/127\.0\.0\.1:\d+\/$/u);
  await address.fill("/docs");
  await address.press("Enter");
  await expect(address).toHaveValue(/^http:\/\/127\.0\.0\.1:\d+\/docs$/u);
  const url = await address.inputValue();
  await preview.getByRole("button", { name: "Copy address" }).click();
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe(url);
  await preview.getByRole("button", { name: "Open in external browser" }).click();
  await expect.poll(() => page.evaluate(() => window.tauminusOpenedLinks)).toEqual([url]);
  await page.getByLabel("New tab", { exact: true }).click();
  await page.getByRole("menuitem", { name: /^Web preview/u }).click();
  await expect(page.getByRole("tab", { name: "Web preview", exact: true })).toHaveCount(1);
  await expect(address).toHaveValue(url);

  await page.getByRole("button", { name: "Close Web preview", exact: true }).click();
  await expect(page.getByText("Preview closed. The tunnel is still running.")).toBeVisible();
  await palette(page).run("Port forwarding");
  await expect(card.getByText("Running", { exact: true })).toBeVisible();
  await expect(card.getByText("0 tabs", { exact: true })).toBeVisible();
});

for (const other of [
  "stopped",
  "active in another project",
  "active in the same project",
] as const) {
  test(`resolves a shared preview rule when the other host is ${other}`, async ({ page }) => {
    await page.addInitScript(
      (otherProject) => {
        const rule = {
          id: "shared",
          kind: "local" as const,
          bind: "loopback",
          port: 0,
          toPort: 3000,
        };
        window.tauminusSeed = {
          groups: [],
          hosts: [
            {
              id: "a",
              label: "Alpha",
              address: "alpha.test",
              forwards: [
                { ...rule, label: "Alpha service", project: otherProject, toHost: "alpha.test" },
              ],
            },
            {
              id: "b",
              label: "Beta",
              address: "beta.test",
              forwards: [
                { ...rule, label: "Beta service", project: "project-1", toHost: "beta.test" },
              ],
            },
          ],
          projects: [
            { host: "b", name: "Web", path: "/web" },
            { host: "a", name: "Archive", path: "/archive" },
          ],
        };
      },
      other === "active in another project" ? "project-2" : "project-1",
    );
    await page.goto("/");
    await frame(page).ready();
    await palette(page).run("Port forwarding");
    const tools = page.getByRole("dialog", { name: "Host tools" });
    if (other !== "stopped") {
      const alpha = tools.getByRole("listitem", { name: "Alpha service" });
      await alpha.getByRole("button", { name: "Start", exact: true }).click();
      await expect(alpha.getByText("Running", { exact: true })).toBeVisible();
    }
    const beta = tools.getByRole("listitem", { name: "Beta service" });
    await beta.getByRole("button", { name: "Start", exact: true }).click();
    await expect(beta.getByText("Running", { exact: true })).toBeVisible();
    await beta.getByRole("button", { name: "Open preview" }).click();
    const preview = page.getByRole("region", { name: "Web preview for Web" });
    const address = preview.getByRole("textbox", { name: "Preview address" });
    if (other === "active in the same project") {
      await expect(
        preview.getByText("this rule id runs on more than one host of the project"),
      ).toBeVisible();
      await expect(address).toBeDisabled();
    } else {
      await expect(address).toBeEditable();
      await address.fill("http://beta.test:3000/docs");
      await address.press("Enter");
      await expect(address).toHaveValue(/^http:\/\/127\.0\.0\.1:\d+\/docs$/u);
    }
  });
}
