// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";
import type { Seed } from "../src/ipc/fake-seed.ts";

// The three 16 × 16 scans contain a black square on white. Each page uses one
// image filter, in order: CCITT Group 4, JBIG2 with an MMR region, then JPEG 2000.
test("paints scanned PDF pages using only bundled decoders", async ({ page, context, baseURL }) => {
  const pdf = readFileSync(new URL("./fixtures/pdf-image-decoders.pdf", import.meta.url));
  const seed: Seed = {
    groups: [],
    hosts: [],
    projects: [],
    files: [{ project: "home", name: "scans.pdf", bytes: Array.from(pdf) }],
  };
  await page.addInitScript((value) => {
    window.tauminusSeed = value;
  }, seed);
  const external: string[] = [];
  const origin = new URL(baseURL!).origin;
  await context.route(/^https?:\/\//u, async (route) => {
    if (new URL(route.request().url()).origin === origin) await route.continue();
    else {
      external.push(route.request().url());
      await route.abort();
    }
  });
  await page.goto("/");
  await page
    .getByRole("region", { name: "Project Inspector" })
    .locator('[data-file-path="scans.pdf"]')
    .click();
  const preview = page.getByRole("region", { name: "PDF preview of scans.pdf" });
  const checkPage = async (number: number) => {
    const pageImage = preview.getByRole("img", { name: `PDF page ${number}` });
    await expect(pageImage).toBeVisible();
    const samples = await pageImage.evaluate((canvas: HTMLCanvasElement) => {
      const ctx = canvas.getContext("2d")!;
      return [0.5, 0.1].map((at) =>
        Array.from(
          ctx.getImageData(Math.floor(at * canvas.width), Math.floor(at * canvas.height), 1, 1)
            .data,
        ),
      );
    });
    expect(samples, `PDF page ${number}`).toEqual([
      [0, 0, 0, 255],
      [255, 255, 255, 255],
    ]);
  };
  const next = preview.getByRole("button", { name: "Next page" });
  await checkPage(1);
  await next.click();
  await checkPage(2);
  await next.click();
  await checkPage(3);
  expect(external).toEqual([]);
});
