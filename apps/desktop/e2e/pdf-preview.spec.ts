// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import type { Seed } from "../src/ipc/fake-seed.ts";
import { frame } from "./pages/index.ts";

/** Two pages with distinct, full-page fills. PDF offsets are byte offsets (all ASCII). */
function documentBytes() {
  const pages = ["1 0 0 rg", "0 0 1 rg"].map((color) => color + " 0 0 100 100 re f\n");
  const objects = [
    "<< /Type /Catalog /Pages 2 0 R /OpenAction << /S /URI /URI (https://pdf.example.invalid/open) >> >>",
    "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
    ...[5, 6].map(
      (stream) =>
        `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents ${stream} 0 R >>`,
    ),
    ...pages.map((data) => `<< /Length ${data.length} >>\nstream\n${data}endstream`),
  ];
  return pdfBytes(objects);
}

function pdfBytes(objects: string[]) {
  let text = "%PDF-1.4\n";
  const offsets = ["0000000000 65535 f "];
  for (const [index, object] of objects.entries()) {
    offsets.push(`${String(text.length).padStart(10, "0")} 00000 n `);
    text += `${index + 1} 0 obj\n${object}\nendobj\n`;
  }
  const start = text.length;
  text += `xref\n0 ${offsets.length}\n${offsets.join("\n")}\ntrailer\n<< /Size ${offsets.length} /Root 1 0 R >>\nstartxref\n${start}\n%%EOF`;
  return Array.from(new TextEncoder().encode(text));
}

function appearance(rgb: string) {
  const paint = `${rgb} rg 0 0 30 30 re f\n`;
  return `<< /Type /XObject /Subtype /Form /BBox [0 0 30 30] /Resources << >> /Length ${paint.length} >>\nstream\n${paint}endstream`;
}

test("reports an incomplete page and still renders the next page", async ({ page }) => {
  const partial = "1 0 0 rg 0 0 100 100 re f /MissingImage Do\n";
  const complete = "0 0 1 rg 0 0 100 100 re f\n";
  const bytes = pdfBytes([
    "<< /Type /Catalog /Pages 2 0 R >>",
    "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>",
    ...[5, 6].map(
      (stream) =>
        `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << /XObject << >> >> /Contents ${stream} 0 R >>`,
    ),
    ...[partial, complete].map((data) => `<< /Length ${data.length} >>\nstream\n${data}endstream`),
  ]);
  await page.addInitScript(
    (seed: Seed) => {
      window.tauminusSeed = seed;
    },
    {
      groups: [],
      hosts: [],
      projects: [],
      files: [{ project: "home", name: "partial.pdf", bytes }],
    },
  );
  await page.goto("/");
  await page
    .getByRole("region", { name: "Project Inspector" })
    .locator('[data-file-path="partial.pdf"]')
    .click();
  const preview = page.getByRole("region", { name: "PDF preview of partial.pdf" });
  await expect(preview.getByRole("alert")).toHaveText("This PDF page could not be rendered.");
  await preview.getByRole("button", { name: "Next page" }).click();
  const canvas = preview.getByRole("img", { name: "PDF page 2" });
  await expect(canvas).toBeVisible();
  expect(
    await canvas.evaluate((el: HTMLCanvasElement) =>
      Array.from(el.getContext("2d")!.getImageData(5, 5, 1, 1).data),
    ),
  ).toEqual([0, 0, 255, 255]);
  await expect(preview.getByRole("alert")).toHaveCount(0);
  await preview.getByRole("button", { name: "Previous page" }).click();
  await expect(preview.getByRole("alert")).toHaveText("This PDF page could not be rendered.");
});

test("paints saved stamp and widget appearances as part of the page", async ({ page }) => {
  const bytes = pdfBytes([
    "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [6 0 R] >> >>",
    "<< /Type /Pages /Count 2 /Kids [3 0 R 4 0 R] >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> /Annots [5 0 R 6 0 R] >>",
    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> >>",
    "<< /Type /Annot /Subtype /Stamp /Rect [10 40 40 70] /F 4 /AP << /N 7 0 R >> >>",
    "<< /Type /Annot /Subtype /Widget /FT /Btn /Ff 65536 /T (Next) /Rect [60 40 90 70] /F 4 /AP << /N 8 0 R >> /A << /S /GoTo /D [4 0 R /Fit] >> >>",
    appearance("1 0 0"),
    appearance("0 0 1"),
  ]);
  await page.addInitScript(
    (seed: Seed) => {
      window.tauminusSeed = seed;
    },
    { groups: [], hosts: [], projects: [], files: [{ project: "home", name: "stamp.pdf", bytes }] },
  );
  await page.goto("/");
  await page
    .getByRole("region", { name: "Project Inspector" })
    .locator('[data-file-path="stamp.pdf"]')
    .click();
  const preview = page.getByRole("region", { name: "PDF preview of stamp.pdf" });
  const canvas = preview.getByRole("img", { name: "PDF page 1" });
  await expect(canvas).toBeVisible();
  const pixels = await canvas.evaluate((el: HTMLCanvasElement) => {
    const context = el.getContext("2d")!;
    return [0.25, 0.75].map((x) =>
      Array.from(context.getImageData(el.width * x, el.height * 0.45, 1, 1).data),
    );
  });
  expect(pixels).toEqual([
    [255, 0, 0, 255],
    [0, 0, 255, 255],
  ]);
  await expect(preview.getByRole("button")).toHaveCount(2);
  await expect(preview.locator('a, input, textarea, select, [contenteditable="true"]')).toHaveCount(
    0,
  );
  const box = await canvas.boundingBox();
  if (!box) throw new Error("Missing PDF page bounds");
  await canvas.click({ position: { x: box.width * 0.75, y: box.height * 0.45 } });
  await expect(preview.getByText("Page 1 of 2")).toBeVisible();
});

test("opens a PDF from the selected remote project", async ({ page }) => {
  const seed: Seed = {
    groups: [],
    hosts: [{ id: "pdf-host", label: "PDF host", address: "pdf.test" }],
    projects: [{ host: "pdf-host", path: "/srv/manuals", name: "Manuals" }],
    files: [{ project: "project-1", name: "remote.pdf", bytes: documentBytes() }],
  };
  await page.addInitScript((value: Seed) => {
    window.tauminusSeed = value;
  }, seed);
  await page.goto("/");
  const workArea = frame(page);
  const host = workArea.host("PDF host");
  if ((await host.getAttribute("aria-expanded")) !== "true") await host.press("ArrowRight");
  await workArea.project("Manuals").click();
  const inspector = page.getByRole("region", { name: "Project Inspector" });
  await inspector.locator('[data-file-path="remote.pdf"]').click();
  const editor = page.getByRole("region", { name: "Editor: remote.pdf" });
  await expect(editor.getByRole("navigation", { name: "File location" })).toContainText("PDF host");
  const canvas = editor.getByRole("img", { name: "PDF page 1" });
  await expect(canvas).toBeVisible();
  expect(
    await canvas.evaluate((el: HTMLCanvasElement) =>
      Array.from(el.getContext("2d")!.getImageData(5, 5, 1, 1).data),
    ),
  ).toEqual([255, 0, 0, 255]);
});

test("opens both pages of the selected PDF offline, then opens a broken PDF", async ({ page }) => {
  const files = [
    { project: "home", name: "report.pdf", bytes: documentBytes() },
    {
      project: "home",
      name: "broken.pdf",
      bytes: Array.from(new TextEncoder().encode("%PDF-1.7 invalid")),
    },
  ];
  await page.addInitScript(
    (seed: Seed) => {
      window.tauminusSeed = seed;
    },
    { groups: [], hosts: [], projects: [], files },
  );
  const outside: string[] = [];
  await page.goto("/");
  await page.getByRole("region", { name: "Project Inspector" }).waitFor();
  await page.route(/^https?:\/\//u, async (route) => {
    if (new URL(route.request().url()).hostname === "localhost") await route.continue();
    else {
      outside.push(route.request().url());
      await route.abort();
    }
  });
  const inspector = page.getByRole("region", { name: "Project Inspector" });
  await inspector.locator('[data-file-path="report.pdf"]').click();
  const preview = page.getByRole("region", { name: "PDF preview of report.pdf" });
  const pixel = async (number: number) => {
    const canvas = preview.getByRole("img", { name: `PDF page ${number}` });
    await expect(canvas).toBeVisible();
    return canvas.evaluate((el: HTMLCanvasElement) =>
      Array.from(el.getContext("2d")!.getImageData(5, 5, 1, 1).data),
    );
  };
  expect(await pixel(1)).toEqual([255, 0, 0, 255]);
  await expect(preview.getByRole("button", { name: "Previous page" })).toBeDisabled();
  await preview.getByRole("button", { name: "Next page" }).click();
  expect(await pixel(2)).toEqual([0, 0, 255, 255]);
  await expect(preview.getByRole("button", { name: "Next page" })).toBeDisabled();
  await preview.getByRole("button", { name: "Previous page" }).click();
  expect(await pixel(1)).toEqual([255, 0, 0, 255]);
  await inspector.locator('[data-file-path="broken.pdf"]').click();
  await expect(page.getByRole("alert")).toHaveText("This PDF could not be opened.");
  await expect(preview).toHaveCount(0);
  await page
    .getByRole("region", { name: /^Editor: / })
    .getByRole("button", { name: "Close", exact: true })
    .click();
  await expect(frame(page).terminalInput).toBeFocused();
  expect(outside).toEqual([]);
});
