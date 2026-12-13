// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type Page, expect, test } from "@playwright/test";

import { commandBlocks } from "./pages/command-blocks.ts";
import { frame, palette } from "./pages/index.ts";

type Entry = "palette" | "toolbar";
type Part = "command" | "output";
type Write = (text: string) => Promise<void>;
declare global {
  interface Window {
    writeBlockFixture?: Write;
    blockFixtureWrites: Promise<void>[];
  }
}

/** Start the real workspace with a private clipboard, before it creates the terminal. */
async function openBlock(
  page: Page,
  {
    write,
    command = "echo block-fixture",
    collapsed,
  }: {
    write?: Write;
    command?: string;
    collapsed?: boolean;
  } = {},
) {
  if (write) await page.exposeFunction("writeBlockFixture", write);
  await page.addInitScript(() => {
    const { writeBlockFixture } = window;
    window.blockFixtureWrites = [];
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: writeBlockFixture && {
        writeText(text: string) {
          const pendingWrite = writeBlockFixture(text);
          window.blockFixtureWrites.push(pendingWrite);
          return pendingWrite;
        },
      },
    });
  });
  await page.goto("/");
  await frame(page).ready();
  if (collapsed) {
    await frame(page).sidebarToggle.click();
    await expect(frame(page).rail).toBeVisible();
    await frame(page).terminalInput.focus();
  }
  // Only the workspace's captured clipboard can complete a write.
  await page.evaluate(() => {
    Object.defineProperty(navigator, "clipboard", { value: undefined });
  });
  await frame(page).run("integrate");
  await frame(page).run(command);
  await commandBlocks(page).hoverText(command);
  await expect(commandBlocks(page).block).toBeVisible();
}

function button(page: Page, part: Part) {
  return commandBlocks(page).block.getByRole("button", { name: `Copy ${part}`, exact: true });
}

async function copy(page: Page, entry: Entry, part: Part) {
  if (entry === "toolbar") {
    await commandBlocks(page).hoverText("echo");
    await button(page, part).click();
  } else await palette(page).run(part === "command" ? "Copy command" : "Copy command output");
}

/** A clipped 1px live region is attached and Playwright-visible, but its text cannot be read. */
async function expectNotice(page: Page, message: string) {
  const live = frame(page).focusedPane.locator('[aria-live="polite"]').filter({ hasText: message });
  await expect(live).toBeVisible();
  await expect(live).toBeInViewport({ ratio: 1 });
  await expect(live).toHaveText(message);
  expect(
    await live.evaluate((region) => {
      const range = document.createRange();
      range.selectNodeContents(region);
      const text = range.getBoundingClientRect();
      const box = region.getBoundingClientRect();
      return (
        text.height > 1 && text.width > 1 && box.width >= text.width && box.height >= text.height
      );
    }),
  ).toBe(true);
}

for (const entry of ["palette", "toolbar"] as const) {
  for (const part of ["command", "output"] as const) {
    test(`${entry} reports the clipboard write result for a block's ${part}`, async ({ page }) => {
      let contents = "earlier fixture text";
      const pending: ((ok: boolean) => void)[] = [];
      await openBlock(page, {
        collapsed: part === "command",
        write: async (text) => {
          const ok = await new Promise<boolean>((resolve) => {
            pending.push(resolve);
          });
          if (!ok) throw new Error("Fixture write rejected");
          contents = text;
        },
      });

      const success = page.getByText(`Copied ${part}`, { exact: true });
      const icon = await button(page, part).innerHTML();
      await copy(page, entry, part);
      await expect.poll(() => pending.length).toBe(1);
      expect(await success.count()).toBe(0);
      if (entry === "toolbar") expect(await button(page, part).innerHTML()).toBe(icon);
      expect(contents).toBe("earlier fixture text");

      pending.shift()!(false);
      await expectNotice(page, "Could not copy to the clipboard");
      await expect(success).toHaveCount(0);
      if (entry === "toolbar") expect(await button(page, part).innerHTML()).toBe(icon);
      expect(contents).toBe("earlier fixture text");

      await copy(page, entry, part);
      await expect.poll(() => pending.length).toBe(1);
      expect(await success.count()).toBe(0);
      pending.shift()!(true);
      await expectNotice(page, `Copied ${part}`);
      if (entry === "toolbar") expect(await button(page, part).innerHTML()).not.toBe(icon);
      expect(contents).toBe(part === "command" ? "echo block-fixture" : "block-fixture");

      // The other control shares the clipboard. Hold the first write until the newer
      // request arrives, then exercise a completed and a rejected first write.
      await copy(page, entry, part);
      await expect.poll(() => pending.length).toBe(1);
      expect(await success.count()).toBe(0);
      if (entry === "toolbar") expect(await button(page, part).innerHTML()).toBe(icon);
      const older = pending.shift()!;
      const newer = part === "command" ? "output" : "command";
      await copy(page, entry === "palette" ? "toolbar" : "palette", newer);
      expect(await page.evaluate(() => window.blockFixtureWrites.length)).toBe(3);
      older(part === "command");
      await expect.poll(() => pending.length).toBe(1);
      expect(await success.count()).toBe(0);
      pending.shift()!(true);
      await page.evaluate(async () => {
        await Promise.allSettled(window.blockFixtureWrites);
      });
      await expectNotice(page, `Copied ${newer}`);
      await expect(page.getByText("Could not copy to the clipboard", { exact: true })).toHaveCount(
        0,
      );
      expect(contents).toBe(newer === "command" ? "echo block-fixture" : "block-fixture");
    });
  }

  test(`${entry} reports an unavailable clipboard`, async ({ page }) => {
    await openBlock(page, { collapsed: true });
    await copy(page, entry, "command");
    await expectNotice(page, "Could not copy to the clipboard");
    await expect(page.getByText("Copied command", { exact: true })).toHaveCount(0);
  });

  test(`${entry} explains a blank output before asking for the clipboard`, async ({ page }) => {
    await openBlock(page, { command: "echo" });
    await copy(page, entry, "output");
    await expectNotice(page, "Nothing to copy: it is blank");
  });
}
