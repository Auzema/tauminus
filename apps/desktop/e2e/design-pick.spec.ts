// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readFileSync } from "node:fs";
import { expect, test } from "@playwright/test";

test.use({ hasTouch: true });

const [hook, collector] = ["design-input.js", "design-pick.js"].map((file) =>
  readFileSync(new URL("../src-tauri/src/preview/" + file, import.meta.url), "utf8"),
);
if (!hook || !collector) throw new Error("Missing picker fixture scripts");

test("a tap picks a button without activating it, and the next tap reaches the page", async ({
  page,
}) => {
  await page.addInitScript({ content: hook });
  const url = "http://127.0.0.1:29350/pick";
  await page.route(url, (r) =>
    r.fulfill({
      contentType: "text/html",
      body: `<button>Inspect control</button><output></output><script>
      const log = document.querySelector("output");
      for (const type of ["touchstart","touchend","pointerdown","click"]) {
        window.addEventListener(type, () => { log.textContent += type + " "; }, true);
      }
    </script>`,
    }),
  );
  await page.goto(url);
  const button = page.getByRole("button", { name: "Inspect control" });
  const box = await button.boundingBox();
  if (!box) throw new Error("Missing button on screen");
  const picked = page.evaluate<string>(
    "(() => {" + collector + "\nreturn pickDesignElement(location.origin);})()",
  );
  await page.waitForFunction("typeof globalThis.cancelDesignPick === 'function'");
  await page.touchscreen.tap(box.x + box.width / 2, box.y + box.height / 2);
  expect(await picked).toContain("Inspect control");
  const events = page.getByRole("status");
  await expect(events).toHaveText("");
  await button.tap();
  await expect
    .poll(async () => ((await events.textContent()) ?? "").trim().split(/\s+/).toSorted())
    .toEqual(["click", "pointerdown", "touchend", "touchstart"]);
});

test("a tap over a sandboxed frame returns a refusal and the next tap submits once", async ({
  page,
}) => {
  const origin = "http://127.0.0.1:29350";
  await page.addInitScript({ content: hook });
  await page.route(origin + "/pick", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: '<iframe title="Form" sandbox="allow-scripts allow-forms" src="/form"></iframe>',
    }),
  );
  await page.route(origin + "/form", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: '<form><button>Submit</button><input aria-label="Draft"><output>0</output></form><script>document.forms[0].onsubmit = e => { e.preventDefault(); const n = document.querySelector("output"); n.value = String(Number(n.value) + 1); };</script>',
    }),
  );
  await page.goto(origin + "/pick");
  const frame = page.frameLocator("iframe");
  const button = frame.getByRole("button", { name: "Submit" });
  const box = await button.boundingBox();
  if (!box) throw new Error("Missing frame button on screen");
  const picked = page.evaluate<string>(
    "(() => {" + collector + "\nreturn pickDesignElement(location.origin);})()",
  );
  await page.waitForFunction("typeof globalThis.cancelDesignPick === 'function'");
  await page.touchscreen.tap(box.x + box.width / 2, box.y + box.height / 2);
  expect(await picked).toBe("!frame");
  await expect(frame.getByRole("status")).toHaveText("0");
  await button.tap();
  await expect(frame.getByRole("status")).toHaveText("1");
  const field = frame.getByRole("textbox", { name: "Draft" });
  await field.click();
  await page.keyboard.type("a");
  const refusal = await page.evaluate<string>(
    "(() => {" + collector + "\nreturn pickDesignElement(location.origin);})()",
  );
  expect(refusal).toBe("!focused-frame");
  await page.keyboard.type("b");
  await expect(field).toHaveValue("ab");
});

test("Escape returns typing to the same field inside a frame", async ({ page }) => {
  const origin = "http://127.0.0.1:29350";
  await page.addInitScript({ content: hook });
  await page.route(origin + "/pick", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: '<iframe title="Editor" src="/editor"></iframe>',
    }),
  );
  await page.route(origin + "/editor", (route) =>
    route.fulfill({
      contentType: "text/html",
      body: '<input aria-label="Draft">',
    }),
  );
  await page.goto(origin + "/pick");
  const field = page.frameLocator("iframe").getByRole("textbox", { name: "Draft" });
  await field.click();
  await page.keyboard.type("a");
  const picked = page.evaluate<string>(
    "(() => {" + collector + "\nreturn pickDesignElement(location.origin);})()",
  );
  await page.waitForFunction("typeof globalThis.cancelDesignPick === 'function'");
  await page.keyboard.press("Escape");
  expect(await picked).toBe("");
  await page.keyboard.type("b");
  await expect(field).toHaveValue("ab");
});
