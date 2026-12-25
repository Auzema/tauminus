// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Locator, type Page } from "@playwright/test";

import type { Seed } from "../src/ipc/fake-seed.ts";
import { frame, palette, settings } from "./pages/index.ts";

/** Home and one more project on This computer. */
const TWO_PROJECTS: Seed = {
  groups: [],
  hosts: [],
  projects: [{ host: null, path: "/home/me/site", name: "site" }],
};

const inspector = (page: Page) => page.getByRole("region", { name: "Project Inspector" });
const row = (page: Page, path: string) => inspector(page).locator(`[data-file-path="${path}"]`);
const editor = (page: Page, path: string) => page.getByRole("region", { name: `Editor: ${path}` });
const text = (page: Page, path: string) => page.getByRole("textbox", { name: `Edit ${path}` });

async function newFile(page: Page, name: string) {
  await inspector(page).getByRole("button", { name: "Project folder actions" }).click();
  await page.getByRole("menuitem", { name: "New file", exact: true }).click();
  const input = inspector(page).getByRole("textbox", { name: "New file", exact: true });
  await input.fill(name);
  await input.press("Enter");
  await expect(input).toHaveCount(0);
}

test("opens a file over the work area as a file tab after the terminal tabs", async ({ page }) => {
  await page.goto("/");
  const workArea = frame(page);
  await expect(workArea.terminalInput).toBeFocused();
  await newFile(page, "notes.txt");
  const tabs = await workArea.tabs.allTextContents();
  const selected = await workArea.tab({ selected: true }).textContent();

  await row(page, "notes.txt").click();
  await expect(text(page, "notes.txt")).toBeFocused();
  expect(await workArea.tabs.allTextContents()).toEqual([...tabs, "notes.txt"]);
  await expect(workArea.fileTab("notes.txt")).toHaveAttribute("aria-selected", "true");
  // Nothing edited yet: the next file opened would take its place.
  await expect(workArea.fileTab("notes.txt")).toHaveAccessibleName("notes.txt, file, preview");
  // It covers the work area exactly, under the strip.
  const box = await editor(page, "notes.txt").boundingBox();
  expect(box).toEqual(await page.locator("[data-work-area]").boundingBox());
  const strip = await workArea.tabList.boundingBox();
  expect(box!.y).toBeGreaterThanOrEqual(strip!.y + strip!.height);
  await expect(editor(page, "notes.txt").getByLabel("Editor status")).toContainText("Plain text");

  // Auto save is on by default: no Save button, and the text saves after a pause.
  await expect(editor(page, "notes.txt").getByRole("button", { name: /^Save/u })).toHaveCount(0);
  await text(page, "notes.txt").pressSequentially("first line");
  await expect(editor(page, "notes.txt").getByText("Unsaved", { exact: true })).toBeVisible();
  await expect(editor(page, "notes.txt").getByText(/^Saved \d\d:\d\d$/u)).toBeVisible();

  // The terminal tab shows the session again; the file tab brings the file back.
  await workArea.tab({ name: selected ?? "" }).click();
  await expect(editor(page, "notes.txt")).toHaveCount(0);
  await expect(workArea.fileTab("notes.txt")).toHaveAttribute("aria-selected", "false");
  await workArea.fileTab("notes.txt").click();
  await expect(text(page, "notes.txt")).toHaveText("first line");
  await expect(workArea.fileTab("notes.txt")).toHaveAccessibleName("notes.txt, file");

  // Edited, the file was kept; another file opens as the preview beside it.
  await newFile(page, "b.txt");
  await row(page, "b.txt").click();
  await expect(text(page, "b.txt")).toBeFocused();
  await expect(workArea.fileTab("b.txt")).toHaveAccessibleName("b.txt, file, preview");
  expect(await workArea.tabs.allTextContents()).toEqual([...tabs, "notes.txt", "b.txt"]);
  // The kept file's tab opens it again; the preview stays until a file takes its place.
  await workArea.fileTab("notes.txt").click();
  await expect(text(page, "notes.txt")).toHaveText("first line");
  expect(await workArea.tabs.allTextContents()).toEqual([...tabs, "notes.txt", "b.txt"]);
  await workArea.tabList.getByRole("button", { name: "Close b.txt" }).click();
  expect(await workArea.tabs.allTextContents()).toEqual([...tabs, "notes.txt"]);
  await expect(text(page, "notes.txt")).toHaveText("first line");

  // Close returns to the session the user was in.
  await editor(page, "notes.txt").getByRole("button", { name: "Close", exact: true }).click();
  await expect(editor(page, "notes.txt")).toHaveCount(0);
  await expect(workArea.fileTab()).toHaveCount(0);
  await expect(workArea.terminalInput).toBeFocused();
  await row(page, "notes.txt").click();
  await expect(text(page, "notes.txt")).toHaveText("first line");
});

for (const gesture of ["double-click", "Enter"]) {
  test(`keeps a clean Files preview after ${gesture} on its tree row`, async ({ page }) => {
    await page.goto("/");
    await newFile(page, "package.json");
    await newFile(page, "vite.config.ts");
    const work = frame(page);
    const file = row(page, "package.json");
    const kept = work.fileTab("package.json");
    await file.click();
    await expect(kept).toHaveAccessibleName("package.json, file, preview");
    if (gesture === "double-click") await file.dblclick();
    else await file.press("Enter");

    await row(page, "vite.config.ts").click();
    await expect(work.fileTab("vite.config.ts")).toHaveAccessibleName(
      "vite.config.ts, file, preview",
    );
    await expect(kept).toHaveAccessibleName("package.json, file");
    await kept.click();
    await expect(text(page, "package.json")).toBeFocused();
  });
}

test("applies the editor indent setting to open and newly opened files", async ({ page }) => {
  await page.addInitScript(
    (seed: Seed) => {
      window.tauminusSeed = seed;
    },
    {
      groups: [],
      hosts: [],
      projects: [],
      files: [
        { project: "home", name: "open.txt", bytes: [...Buffer.from("\tx")] },
        { project: "home", name: "next.txt", bytes: [...Buffer.from("\ty")] },
      ],
    },
  );
  await page.goto("/");
  const preferences = settings(page);
  const changeIndent = async (option: string) => {
    await preferences.openFromAppMenu();
    await preferences.group("Files & transfers");
    await preferences.choose("Editor indent", option);
    await page.keyboard.press("Escape");
  };
  await preferences.openFromAppMenu();
  await preferences.group("Files & transfers");
  await preferences.choose("Auto save", "Off");
  await preferences.choose("Editor indent", "4 spaces");
  await page.keyboard.press("Escape");
  await row(page, "open.txt").click();
  const source = text(page, "open.txt");
  const doc = editor(page, "open.txt");
  await source.press("ArrowRight");
  await source.press("Tab");
  await expect(source).toHaveJSProperty("textContent", "\t    x");
  await expect(doc.getByText("Ln 1, Col 9")).toBeVisible();

  await changeIndent("2 spaces");
  await expect(source).toHaveCSS("tab-size", "2");
  await expect(doc.getByText("Spaces: 2")).toBeVisible();
  await expect(doc.getByText("Ln 1, Col 7")).toBeVisible();
  await expect(doc.getByText("Unsaved", { exact: true })).toBeVisible();
  await source.press("ControlOrMeta+z");
  await expect(source).toHaveJSProperty("textContent", "\tx");
  await source.press("Tab");
  await expect(source).toHaveJSProperty("textContent", "\t  x");
  await doc.getByRole("button", { name: /^Save/u }).click();

  await row(page, "next.txt").click();
  const next = text(page, "next.txt");
  await expect(next).toHaveCSS("tab-size", "2");
  await next.press("Tab");
  await expect(next).toHaveJSProperty("textContent", "  \ty");

  await changeIndent("Detect from file");
  await expect(next).toHaveCSS("tab-size", "4");
  await expect(editor(page, "next.txt").getByText("Tabs", { exact: true })).toBeVisible();
  await next.press("Tab");
  await expect(next).toHaveJSProperty("textContent", "  \t\ty");
});

test("keeps a double-clicked file after the user resolves unsaved edits", async ({ page }) => {
  await page.goto("/");
  await settings(page).openFromAppMenu();
  await settings(page).group("Files & transfers");
  await settings(page).choose("Auto save", "Off");
  await page.keyboard.press("Escape");
  await newFile(page, "a.txt");
  await newFile(page, "b.txt");
  await newFile(page, "c.txt");
  await row(page, "a.txt").click();
  await text(page, "a.txt").fill("unsaved draft");

  const work = frame(page);
  const target = row(page, "b.txt");
  const prompt = page.getByRole("dialog", { name: "Unsaved changes in a.txt" });
  await target.click();
  await prompt.getByRole("button", { name: "Keep editing" }).click();
  await expect(text(page, "a.txt")).toHaveText("unsaved draft");
  await target.dblclick();
  await expect(prompt).toBeVisible();
  await prompt.getByRole("button", { name: "Keep editing" }).click();
  await expect(text(page, "a.txt")).toHaveText("unsaved draft");
  await expect(work.fileTab("b.txt")).toHaveCount(0);

  // The browser still identifies a double click when the person uses a slower interval.
  await target.dblclick({ delay: 650 });
  await prompt.getByRole("button", { name: "Discard" }).click();
  await expect(text(page, "b.txt")).toBeFocused();
  await row(page, "c.txt").click();
  await expect(work.fileTab("c.txt")).toHaveAccessibleName("c.txt, file, preview");
  await expect(work.fileTab("b.txt")).toHaveAccessibleName("b.txt, file");
  await work.fileTab("b.txt").click();
  await expect(text(page, "b.txt")).toBeFocused();
});

test("keeps project file tabs reachable before its first terminal", async ({ page }) => {
  await page.addInitScript((seed) => {
    window.tauminusSeed = seed;
  }, TWO_PROJECTS);
  await page.goto("/");
  const work = frame(page);
  await work.project("site").click();
  await expect(work.tabs).toHaveCount(0);
  await newFile(page, "alpha.txt");
  await row(page, "alpha.txt").click();
  const alpha = work.fileTab("alpha.txt");
  await expect(alpha).toHaveAccessibleName("alpha.txt, file, preview");
  await newFile(page, "beta.txt");
  await row(page, "beta.txt").click();
  const beta = work.fileTab("beta.txt");
  await expect(beta).toHaveAccessibleName("beta.txt, file, preview");
  await expect(alpha).toHaveCount(0);
  await beta.dblclick();
  await row(page, "alpha.txt").click();
  await expect(work.tabs).toHaveText(["beta.txt", "alpha.txt"]);
  await text(page, "alpha.txt").fill("site alpha");
  await expect(editor(page, "alpha.txt").getByText(/^Saved /u)).toBeVisible();
  await expect(alpha).toHaveAccessibleName("alpha.txt, file");
  await beta.click();
  await expect(text(page, "beta.txt")).toBeFocused();
  await text(page, "beta.txt").fill("site beta");
  await expect(editor(page, "beta.txt").getByText(/^Saved /u)).toBeVisible();
  await work.project("Home").click();
  await expect(work.fileTab()).toHaveCount(0);
  await expect(work.terminalInput).toBeFocused();
  await expect(inspector(page).getByRole("tree", { name: "Files in Home" })).toBeVisible();
  await page.getByRole("button", { name: "Hide Inspector" }).click();
  await work.project("site").click();
  await expect(beta).toHaveAttribute("aria-selected", "true");
  await expect(text(page, "beta.txt")).toHaveText("site beta");
  // Make both choices in one browser turn while alpha's connection lookup is pending.
  const pickAfterAlpha = async (next: Locator) => {
    await alpha.evaluate(
      (first, second) => {
        first.dispatchEvent(new MouseEvent("click", { bubbles: true }));
        second.dispatchEvent(new MouseEvent("click", { bubbles: true }));
      },
      await next.elementHandle(),
    );
  };
  await pickAfterAlpha(beta);
  await expect(beta).toHaveAttribute("aria-selected", "true");
  await expect(text(page, "beta.txt")).toHaveText("site beta");
  await pickAfterAlpha(work.project("Home"));
  await expect(work.terminalInput).toBeFocused();
  await expect(work.fileTab()).toHaveCount(0);
  await work.project("site").click();
  await expect(beta).toHaveAttribute("aria-selected", "true");
  await expect(text(page, "beta.txt")).toHaveText("site beta");
  await alpha.click();
  await expect(alpha).toHaveAttribute("aria-selected", "true");
  await expect(text(page, "alpha.txt")).toHaveText("site alpha");
  await work.tabList.getByRole("button", { name: "Close alpha.txt" }).click();
  await expect(beta).toHaveAttribute("aria-selected", "true");
  await expect(text(page, "beta.txt")).toHaveText("site beta");
  await work.tabList.getByRole("button", { name: "Close beta.txt" }).click();
  await expect(work.tabs).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Open terminal", exact: true })).toBeVisible();

  // Starting this project's first terminal selects it and keeps the open file available.
  await page.getByRole("button", { name: "Show Inspector" }).click();
  await row(page, "alpha.txt").click();
  await page.getByRole("button", { name: "New tab", exact: true }).click();
  await work.launcher
    .getByRole("group", { name: "Terminal", exact: true })
    .getByRole("menuitem")
    .first()
    .click();
  await expect(work.terminalInput).toBeFocused();
  await expect(alpha).toHaveAttribute("aria-selected", "false");
  await alpha.click();
  await expect(text(page, "alpha.txt")).toBeFocused();
});

test("unsaved text survives Host tools and a switch to another project", async ({ page }) => {
  await page.addInitScript((seed) => {
    window.tauminusSeed = seed;
  }, TWO_PROJECTS);
  await page.goto("/");
  const workArea = frame(page);
  // With auto save off, the text stays unsaved until the user saves it.
  await settings(page).openFromAppMenu();
  await expect(settings(page).dialog).toBeVisible();
  await settings(page).group("Files & transfers");
  await settings(page).choose("Auto save", "Off");
  await expect(settings(page).dialog.getByRole("button", { name: "Auto save" })).toHaveText("Off");
  await page.keyboard.press("Escape");
  await expect(settings(page).dialog).toHaveCount(0);
  await newFile(page, "draft.txt");
  await row(page, "draft.txt").click();
  await text(page, "draft.txt").pressSequentially("kept");
  await expect(editor(page, "draft.txt").getByText("Unsaved", { exact: true })).toBeVisible();

  // A Host tools dialog over everything; closing it comes back to the text.
  await palette(page).runFromHeader("Add host");
  const connect = page.getByRole("dialog");
  await expect(connect).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(connect).toHaveCount(0);
  await expect(text(page, "draft.txt")).toBeFocused();
  await expect(text(page, "draft.txt")).toHaveText("kept");

  // Another project's work area shows its own terminal; this one keeps the text.
  await workArea.project("site").click();
  await expect(editor(page, "draft.txt")).toHaveCount(0);
  await workArea.project("Home").click();
  await expect(text(page, "draft.txt")).toHaveText("kept");
  await expect(editor(page, "draft.txt").getByText("Unsaved", { exact: true })).toBeVisible();
  await expect(editor(page, "draft.txt").getByRole("button", { name: /^Save/u })).toBeEnabled();

  // Closing it now asks first.
  await editor(page, "draft.txt").getByRole("button", { name: "Close", exact: true }).click();
  const ask = page.getByRole("dialog", { name: "Unsaved changes in draft.txt" });
  await expect(ask.getByRole("button", { name: "Keep editing" })).toBeFocused();
  await ask.getByRole("button", { name: "Discard" }).click();
  await expect(editor(page, "draft.txt")).toHaveCount(0);
});

test("renders edited Markdown beside its source without loading remote images or raw HTML", async ({
  page,
}) => {
  const imageURL = "https://preview.example.invalid/readme.png";
  let imageRequests = 0;
  await page.route(imageURL, async (route) => {
    imageRequests++;
    await route.abort();
  });
  await page.goto("/");
  await newFile(page, "README.md");
  await row(page, "README.md").click();
  const source = text(page, "README.md");
  await expect(source).toBeFocused();
  const markdown = [
    "# Release notes",
    "",
    "Review **the draft**.",
    "",
    '<script type="text/plain">unused markup</script>',
    "",
    `![external diagram](${imageURL})`,
  ].join("\n");
  await page.keyboard.insertText(markdown);
  const preview = editor(page, "README.md").getByLabel("Markdown preview");
  await expect(preview.getByRole("heading", { name: "Release notes" })).toBeVisible();
  await expect(preview.locator("strong")).toHaveText("the draft");
  await expect(source).toContainText(imageURL);
  await expect(preview.locator("script, img")).toHaveCount(0);
  await expect(preview).not.toContainText("unused markup");
  expect(imageRequests).toBe(0);
});

test("Markdown switches between source, split and preview, remembers it, and keeps split in step", async ({
  page,
}) => {
  const lines = ["# Notes", ""];
  for (let i = 1; i <= 60; i++) lines.push(`## Part ${i}`, "", `Text of part ${i}.`, "");
  const seed: Seed = {
    groups: [],
    hosts: [],
    projects: [],
    files: [{ project: "home", name: "notes.md", bytes: [...Buffer.from(lines.join("\n"))] }],
  };
  await page.addInitScript((value: Seed) => {
    window.tauminusSeed = value;
  }, seed);
  await page.goto("/");
  await row(page, "notes.md").click();
  const doc = editor(page, "notes.md");
  const preview = doc.getByLabel("Markdown preview");
  const view = (name: string) => doc.getByRole("button", { name, exact: true });
  // Split by default: the source and its preview side by side.
  await expect(text(page, "notes.md")).toBeVisible();
  await expect(preview.getByRole("heading", { name: "Notes" })).toBeVisible();
  await expect(view("Split")).toHaveAttribute("aria-pressed", "true");

  // Scrolling the source brings the preview to the same part.
  const scroller = doc.locator(".cm-scroller");
  await scroller.hover();
  await scroller.evaluate((element) => {
    element.scrollTop = element.scrollHeight / 2;
  });
  await expect.poll(() => preview.evaluate((element) => element.scrollTop)).toBeGreaterThan(200);
  // The first part heading the source shows is at the same height in the preview. The
  // source's first visible line may be a blank or text line, as soft wrap moves it.
  const firstPart = () =>
    scroller.evaluate((element) => {
      const top = element.getBoundingClientRect().top;
      for (const line of element.querySelectorAll(".cm-line")) {
        const name = /^## (Part \d+)$/u.exec(line.textContent)?.[1];
        const offset = line.getBoundingClientRect().top - top;
        if (name && offset >= 0) return { name, offset };
      }
      throw new Error("the source shows no part heading");
    });
  await expect
    .poll(async () => {
      const { name, offset } = await firstPart();
      const heading = preview.getByRole("heading", { name, exact: true });
      const [h, p] = await Promise.all([heading.boundingBox(), preview.boundingBox()]);
      return Math.abs(h!.y - p!.y - offset);
    })
    .toBeLessThan(40); // Under half of a part, which is 83 px high in the preview.

  // Preview only, and still so after a reload.
  await view("Preview").click();
  await expect(text(page, "notes.md")).toBeHidden();
  await expect(preview).toBeVisible();
  await page.reload();
  await row(page, "notes.md").click();
  await expect(view("Preview")).toHaveAttribute("aria-pressed", "true");
  await expect(preview).toBeVisible();
  await expect(text(page, "notes.md")).toBeHidden();

  // Source only; long lines do not wrap until Alt+Z.
  await view("Source").click();
  await expect(preview).toBeHidden();
  const wrap = doc.getByRole("button", { name: "Word wrap" });
  await expect(wrap).toHaveAttribute("aria-pressed", "false");
  await text(page, "notes.md").click();
  await page.keyboard.press("Alt+z");
  await expect(wrap).toHaveAttribute("aria-pressed", "true");
  await expect(text(page, "notes.md")).toHaveClass(/cm-lineWrapping/u);
  await wrap.click();
  await expect(text(page, "notes.md")).not.toHaveClass(/cm-lineWrapping/u);
});

const PIXEL_PNG = Array.from(
  Buffer.from(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+/S64AAAAASUVORK5CYII=",
    "base64",
  ),
);

test("opens a PNG from project bytes without requesting an image over HTTP", async ({ page }) => {
  const name = "pixel.png";
  await page.addInitScript(
    (seed: Seed) => {
      window.tauminusSeed = seed;
    },
    { groups: [], hosts: [], projects: [], files: [{ project: "home", name, bytes: PIXEL_PNG }] },
  );
  await page.goto("/");
  const file = row(page, name);
  await expect(file).toBeVisible();
  const imageRequests: string[] = [];
  page.on("request", (request) => {
    if (request.resourceType() === "image" && /^https?:/u.test(request.url())) {
      imageRequests.push(request.url());
    }
  });
  await file.click();
  const image = editor(page, name).getByRole("img", { name });
  await expect(image).toHaveAttribute("src", /^blob:/u);
  expect(
    await image.evaluate(async (element: HTMLImageElement) => {
      await element.decode();
      return [element.naturalWidth, element.naturalHeight];
    }),
  ).toEqual([1, 1]);
  expect(imageRequests).toEqual([]);
});

test("reports a truncated PNG in the editor and recovers on the next image", async ({ page }) => {
  await page.addInitScript(
    (seed: Seed) => {
      window.tauminusSeed = seed;
    },
    {
      groups: [],
      hosts: [],
      projects: [],
      files: [
        // Keep the PNG signature and IHDR but omit the pixel data.
        { project: "home", name: "incomplete.png", bytes: PIXEL_PNG.slice(0, 33) },
        { project: "home", name: "pixel.png", bytes: PIXEL_PNG },
      ],
    },
  );
  await page.goto("/");
  await row(page, "incomplete.png").click();
  const broken = editor(page, "incomplete.png");
  await expect(broken.getByRole("alert")).toBeVisible();
  await expect(broken.getByRole("alert")).toHaveText("This image could not be opened.");
  await expect(broken.getByRole("img")).toBeHidden();

  await row(page, "pixel.png").click();
  const valid = editor(page, "pixel.png");
  const image = valid.getByRole("img", { name: "pixel.png" });
  await expect(image).toBeVisible();
  await expect(image).toHaveJSProperty("naturalWidth", 1);
  await expect(valid.getByRole("alert")).toHaveCount(0);
});

test("retries the embedded JavaScript grammar after a failed request and another Markdown edit", async ({
  page,
}) => {
  // Vite serves the dependency by name in dev and emits the lazy grammar with a hash.
  const scriptChunk = /\/(?:@codemirror_lang-javascript|assets\/grammar-[\w-]{8})\.js(?:\?|$)/u;
  let available = false;
  let failures = 0;
  let retries = 0;
  await page.route(scriptChunk, async (route) => {
    if (available) {
      retries++;
      await route.continue();
    } else {
      failures++;
      await route.fulfill({ status: 503, contentType: "text/javascript", body: "" });
    }
  });
  await page.goto("/");
  await newFile(page, "retry.md");
  await row(page, "retry.md").click();
  const source = text(page, "retry.md");
  await expect(source).toBeFocused();
  await page.keyboard.insertText("# Original heading\n\n");
  const preview = editor(page, "retry.md").getByLabel("Markdown preview");
  const heading = preview.getByRole("heading", { name: "Original heading" });
  await expect(heading).toBeVisible();
  expect(failures).toBe(0);

  const rejected = page.waitForEvent(
    "console",
    (message) =>
      message.type() === "error" &&
      message.text().includes("Failed to fetch dynamically imported module") &&
      scriptChunk.test(message.text()),
  );
  await page.keyboard.insertText("<script>const original = 1;</script>");
  await rejected;
  expect(failures).toBeGreaterThan(0);
  await expect(source).toContainText("const original = 1");
  const originalKeyword = source.locator("span").filter({ hasText: /^const$/u });
  await expect(originalKeyword).toHaveCount(0);
  await expect(heading).toBeVisible();

  available = true;
  await page.keyboard.insertText("\n\n## Edited heading\n\n<script>let recovered = 2;</script>");
  await expect(preview.getByRole("heading", { name: "Edited heading" })).toBeVisible();
  await expect(originalKeyword).toBeVisible();
  await expect(source.locator("span").filter({ hasText: /^let$/u })).toBeVisible();
  expect(retries).toBeGreaterThan(0);
});
