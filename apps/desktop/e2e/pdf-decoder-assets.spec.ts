// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readFileSync } from "node:fs";
import { expect, test, type Locator } from "@playwright/test";
import type { Seed } from "../src/ipc/fake-seed.ts";

declare global {
  interface Window {
    releasePdfErrors: () => number;
  }
}

// Hold only the preview's worker observer. PDF.js still receives and processes
// its real operator stream, so the canvas can finish before the app sees the error.
function deferPreviewErrors() {
  const observed = new WeakSet<Worker>();
  const held: Array<() => void> = [];
  window.releasePdfErrors = () => {
    const pending = held.splice(0);
    for (const notify of pending) notify();
    return pending.length;
  };
  Object.defineProperty(Worker.prototype, "addEventListener", {
    value(
      this: Worker,
      type: string,
      listener: EventListenerOrEventListenerObject | null,
      options?: AddEventListenerOptions | boolean,
    ) {
      if (type !== "message" || typeof listener !== "function" || observed.has(this)) {
        return EventTarget.prototype.addEventListener.call(this, type, listener, options);
      }
      observed.add(this);
      return EventTarget.prototype.addEventListener.call(
        this,
        type,
        (event) => {
          if (
            event instanceof MessageEvent &&
            event.data?.reason?.message === "Image exceeded maximum allowed size and was removed."
          ) {
            held.push(() => listener.call(this, event));
          } else {
            listener.call(this, event);
          }
        },
        options,
      );
    },
  });
}

async function expectScan(pageImage: Locator) {
  await expect(pageImage).toBeVisible();
  const samples = await pageImage.evaluate((canvas: HTMLCanvasElement) => {
    const ctx = canvas.getContext("2d")!;
    return [0.5, 0.1].map((at) =>
      Array.from(
        ctx.getImageData(Math.floor(at * canvas.width), Math.floor(at * canvas.height), 1, 1).data,
      ),
    );
  });
  expect(samples).toEqual([
    [0, 0, 0, 255],
    [255, 255, 255, 255],
  ]);
}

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
    await expectScan(pageImage);
  };
  const next = preview.getByRole("button", { name: "Next page" });
  await checkPage(1);
  await next.click();
  await checkPage(2);
  await next.click();
  await checkPage(3);
  expect(external).toEqual([]);
});

test("explains the pixel limit for a page containing one large JPEG scan", async ({ page }) => {
  // The first page contains a real 3,780 × 5,346 grayscale JPEG and no text layer.
  const pdf = readFileSync(new URL("./fixtures/pdf-over-image-limit.pdf", import.meta.url));
  expect(pdf.byteLength).toBeLessThan(1024 * 1024);
  const seed: Seed = {
    groups: [],
    hosts: [],
    projects: [],
    files: [{ project: "home", name: "inspection.pdf", bytes: Array.from(pdf) }],
  };
  await page.addInitScript((value) => {
    window.tauminusSeed = value;
  }, seed);
  await page.goto("/");
  await page
    .getByRole("region", { name: "Project Inspector" })
    .locator('[data-file-path="inspection.pdf"]')
    .click();
  const preview = page.getByRole("region", { name: "PDF preview of inspection.pdf" });
  await expect(preview.getByRole("alert")).toHaveText(
    "This page contains an image larger than the preview limit of 16,777,216 pixels.",
  );
  await expect(preview.getByRole("img", { name: "PDF page 1" })).toHaveCount(0);
});

test("reports the oversized image in a saved stamp and paints the small stamp", async ({
  page,
}) => {
  // Page two embeds the same large JPEG solely in its saved full-page stamp.
  // Page three has the same appearance structure with a 64 × 64 JPEG.
  const pdf = readFileSync(new URL("./fixtures/pdf-over-image-limit.pdf", import.meta.url));
  const seed: Seed = {
    groups: [],
    hosts: [],
    projects: [],
    files: [{ project: "home", name: "stamped.pdf", bytes: Array.from(pdf) }],
  };
  await page.addInitScript((value) => {
    window.tauminusSeed = value;
  }, seed);
  await page.goto("/");
  await page
    .getByRole("region", { name: "Project Inspector" })
    .locator('[data-file-path="stamped.pdf"]')
    .click();
  const preview = page.getByRole("region", { name: "PDF preview of stamped.pdf" });
  await preview.getByRole("button", { name: "Next page" }).click();
  await expect(preview.getByText("Page 2 of 3")).toBeVisible();
  await expect(preview.getByRole("alert")).toHaveText(
    "This page contains an image larger than the preview limit of 16,777,216 pixels.",
  );
  await expect(preview.getByRole("img", { name: "PDF page 2" })).toHaveCount(0);
  await preview.getByRole("button", { name: "Next page" }).click();
  await expectScan(preview.getByRole("img", { name: "PDF page 3" }));
  await expect(preview.getByRole("alert")).toHaveCount(0);
});

for (const switchDocument of [false, true]) {
  test(`delivers a late image error ${switchDocument ? "only to the previous document" : "to the already painted page"}`, async ({
    page,
  }) => {
    const files = [
      { name: "inspection.pdf", fixture: "pdf-over-image-limit.pdf" },
      { name: "scans.pdf", fixture: "pdf-image-decoders.pdf" },
    ].map(({ name, fixture }) => ({
      project: "home",
      name,
      bytes: Array.from(readFileSync(new URL("./fixtures/" + fixture, import.meta.url))),
    }));
    const seed: Seed = { groups: [], hosts: [], projects: [], files };
    await page.addInitScript((value) => {
      window.tauminusSeed = value;
    }, seed);
    await page.addInitScript(deferPreviewErrors);
    await page.goto("/");
    const inspector = page.getByRole("region", { name: "Project Inspector" });
    await inspector.locator('[data-file-path="inspection.pdf"]').click();
    await expect(page.getByRole("img", { name: "PDF page 1" })).toBeVisible();
    if (switchDocument) {
      await inspector.locator('[data-file-path="scans.pdf"]').click();
      const next = page.getByRole("region", { name: "PDF preview of scans.pdf" });
      await expect(next.getByRole("img", { name: "PDF page 1" })).toBeVisible();
      expect(await page.evaluate(() => window.releasePdfErrors())).toBe(1);
      await expectScan(next.getByRole("img", { name: "PDF page 1" }));
      await expect(next.getByRole("alert")).toHaveCount(0);
      await next.getByRole("button", { name: "Next page" }).click();
      await expect(next.getByRole("img", { name: "PDF page 2" })).toBeVisible();
      await expect(next.getByRole("alert")).toHaveCount(0);
    } else {
      expect(await page.evaluate(() => window.releasePdfErrors())).toBe(1);
      await expect(page.getByRole("alert")).toHaveText(
        "This page contains an image larger than the preview limit of 16,777,216 pixels.",
      );
      await expect(page.getByRole("img", { name: "PDF page 1" })).toHaveCount(0);
    }
  });
}
