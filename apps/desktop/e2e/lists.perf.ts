// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { writeFile } from "node:fs/promises";
import { expect, test } from "@playwright/test";
import type { Page } from "@playwright/test";
import type * as probes from "./fixtures/list-performance.ts";

async function seed(page: Page, hostCount: number, projectCount: number, fileCount = 0) {
  await page.addInitScript(
    ({ hosts, projects, files }) => {
      window.tauminusSeed = {
        groups: [],
        hosts: Array.from({ length: hosts }, (_, i) => ({
          id: "h" + i,
          label: "host-" + String(i).padStart(5, "0"),
          address: "host-" + i + ".example.test",
        })),
        projects: Array.from({ length: projects }, (_, i) => ({
          host: hosts ? "h" + i : null,
          name: projects === 1 ? "Bench project" : "Project " + i,
          path: "/bench/" + i,
        })),
        files: Array.from({ length: files }, (_, i) => ({
          project: "project-1",
          name: "file-" + String(i).padStart(4, "0") + ".txt",
          bytes: [],
        })),
      };
    },
    { hosts: hostCount, projects: projectCount, files: fileCount },
  );
}

async function open(page: Page) {
  await page.goto("/");
  await page.locator(".xterm-rows").first().waitFor();
}

const sampleCounts = {
  hosts: { hostP95: 24, scrollDrop: 181 },
  palette: { paletteP95: 24 },
  agents: { regroupP95: 50, toggleP95: 50 },
  files: { files: 1 },
  changes: { changes: 1 },
} satisfies Record<keyof typeof probes, Record<string, number>>;

async function check(page: Page, surface: keyof typeof probes) {
  const results = await page.evaluate(async (name) => {
    const url = "/list-performance.js";
    const bench: typeof probes = await import(url);
    return bench[name]();
  }, surface);
  // Keep the full precision, including budget misses, outside the measured window.
  await writeFile(test.info().outputPath(surface + ".json"), JSON.stringify(results));
  for (const { name, value, under, samples } of results) {
    expect(samples.every((sample) => Number.isFinite(sample) && sample >= 0)).toBe(true);
    // oxlint-disable-next-line no-console -- The CI log is the measured budget report.
    console.log(name + ": " + value.toFixed(2) + " (budget < " + under + ")");
    expect.soft(value, name).toBeLessThan(under);
  }
  expect(results.map(({ key, samples }) => [key, samples.length])).toEqual(
    Object.entries(sampleCounts[surface]),
  );
}

test("host search and scrolling with 10,000 hosts and 2,000 projects", async ({ page }) => {
  test.setTimeout(120_000);
  await seed(page, 10_000, 2000);
  await open(page);
  await page.getByRole("treeitem", { name: "host-00000", exact: true }).waitFor();
  const sidebar = page.getByRole("complementary", { name: "Hosts" });
  await sidebar.getByRole("button", { name: "More host actions" }).click();
  await page.getByRole("menuitem", { name: "Search hosts" }).click();
  await sidebar.getByRole("searchbox", { name: "Search hosts" }).waitFor();
  await check(page, "hosts");
});

test("palette ranking at exactly 2,000 commands", async ({ page }) => {
  await open(page);
  await page.keyboard.press("Control+Shift+P");
  const list = page.getByRole("listbox", { name: "Commands" });
  await list.getByRole("option").first().waitFor();
  const options = list.getByRole("option");
  const size = await options.first().getAttribute("aria-setsize");
  const extra = 2000 - (size ? Number(size) : await options.count());
  await seed(page, Math.floor(extra / 2), extra % 2);
  await open(page);
  await page.getByRole("treeitem", { name: "host-00000", exact: true }).waitFor();
  await page.keyboard.press("Control+Shift+P");
  await list.waitFor();
  const field = page.getByRole("combobox", { name: "Search commands" });
  await field.press("ArrowUp");
  await expect(list.getByRole("option", { selected: true })).toBeInViewport();
  await field.press("ArrowDown");
  await expect(list.getByRole("option", { selected: true })).toBeInViewport();
  await check(page, "palette");
  await field.press("ArrowUp");
  const last = list.getByRole("option", { selected: true });
  await expect(last).toBeInViewport();
  expect(await last.getAttribute("aria-posinset")).toBe(await last.getAttribute("aria-setsize"));
  await field.press("ArrowDown");
  await expect(list.getByRole("option", { selected: true })).toHaveAttribute("aria-posinset", "1");
  await field.fill("host-00900");
  await expect(list.getByRole("option")).toHaveCount(2);
  const first = await field.getAttribute("aria-activedescendant");
  await field.press("ArrowDown");
  await expect(field).not.toHaveAttribute("aria-activedescendant", first!);
  await field.press("ArrowDown");
  await expect(field).toHaveAttribute("aria-activedescendant", first!);
});

test("500 Agents regroup during 50 status changes per second", async ({ page }) => {
  await open(page);
  await check(page, "agents");
});

for (const name of ["files", "changes"] as const) {
  test(name + " with 5,000 entries", async ({ page }) => {
    await seed(page, 0, 1, name === "files" ? 5000 : 0);
    await open(page);
    const host = page.getByRole("treeitem", { name: "This computer", exact: true });
    if ((await host.getAttribute("aria-expanded")) === "false") await host.press("ArrowRight");
    const project = page.getByRole("treeitem", { name: "Bench project", exact: true });
    await project.waitFor();
    if (name === "changes") await project.click();
    await check(page, name);
  });
}
