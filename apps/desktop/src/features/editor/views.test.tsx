// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Markdown's Source / Split / Preview switch, soft wrap with Alt+Z, the
// preview's source line marks and the split view's scroll sync.

import "@/app/styles.css";
import { afterEach, expect, it } from "vitest";
import { render } from "vitest-browser-react";
import { page, userEvent } from "vitest/browser";

import { EditorStore } from "./editor-store.ts";
import { renderMarkdown } from "./markdown-preview.ts";
import { type SourceScroll, linkScroll, topForLine, normalize, measure } from "./scroll-sync.ts";
import { Mounted, disposeShells, fixture, textbox, viewOf } from "./test-support.tsx";

afterEach(() => {
  disposeShells();
  localStorage.clear();
  document.querySelectorAll("[data-test-scroll]").forEach((element) => element.remove());
});

const frame = () => new Promise((resolve) => requestAnimationFrame(() => resolve(undefined)));

it("opens Markdown side by side and switches to source or preview from the header", async () => {
  const f = await fixture();
  await f.files.write("p", "note.md", "# Report\n\nBody text\n");
  await render(<Mounted f={f} />);
  f.store.open(f.request("note.md"));
  const editor = page.getByRole("region", { name: "Editor: note.md" });
  const preview = editor.getByLabelText("Markdown preview");
  const shows = (selector: string) =>
    editor.element().querySelector(selector)?.checkVisibility() ?? false;
  await expect.element(textbox("note.md")).toBeVisible();
  await expect.element(preview.getByRole("heading", { name: "Report" })).toBeVisible();
  await expect
    .element(editor.getByRole("button", { name: "Split" }))
    .toHaveAttribute("aria-pressed", "true");

  await editor.getByRole("button", { name: "Preview" }).click();
  await expect.element(preview).toBeVisible();
  await expect.poll(() => shows(".tm-editor-text")).toBe(false);
  await expect
    .element(editor.getByRole("button", { name: "Preview" }))
    .toHaveAttribute("aria-pressed", "true");

  await editor.getByRole("button", { name: "Source" }).click();
  await expect.element(textbox("note.md")).toBeVisible();
  await expect.poll(() => shows(".tm-editor-preview")).toBe(false);
  expect(f.store.getSnapshot().views.markdown).toBe("source");
});

it("shows no view switch for a file with no preview", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  f.store.open(f.request("src/app.ts"));
  const editor = page.getByRole("region", { name: "Editor: src/app.ts" });
  await expect.element(textbox("src/app.ts")).toBeVisible();
  await expect.element(editor.getByRole("button", { name: "Word wrap" })).toBeVisible();
  expect(editor.getByRole("button", { name: "Split" }).elements()).toHaveLength(0);
  expect(editor.getByLabelText("Markdown preview").elements()).toHaveLength(0);
});

it("remembers the view per file kind in storage, and ignores a value it does not know", () => {
  const first = new EditorStore(undefined, { storage: localStorage });
  expect(first.getSnapshot().views.markdown).toBe("split");
  first.setView("markdown", "preview");
  expect(localStorage.getItem("tauminus.editor.view.markdown")).toBe("preview");
  expect(new EditorStore(undefined, { storage: localStorage }).getSnapshot().views.markdown).toBe(
    "preview",
  );
  localStorage.setItem("tauminus.editor.view.markdown", "sideways");
  expect(new EditorStore(undefined, { storage: localStorage }).getSnapshot().views.markdown).toBe(
    "split",
  );
});

it("does not soft wrap by default; the header button and Alt+Z turn it on and off", async () => {
  const f = await fixture();
  await render(<Mounted f={f} />);
  f.store.open(f.request("src/app.ts"));
  const view = await viewOf("src/app.ts");
  const wrap = page.getByRole("button", { name: "Word wrap" });
  const wrapping = () => view.contentDOM.classList.contains("cm-lineWrapping");
  expect(wrapping()).toBe(false);
  await expect.element(wrap).toHaveAttribute("aria-pressed", "false");

  await wrap.click();
  await expect.element(wrap).toHaveAttribute("aria-pressed", "true");
  await expect.poll(wrapping).toBe(true);

  view.focus();
  await userEvent.keyboard("{Alt>}z{/Alt}");
  await expect.element(wrap).toHaveAttribute("aria-pressed", "false");
  await expect.poll(wrapping).toBe(false);
  // Alt+Z typed nothing.
  expect(view.state.doc.toString()).not.toContain("z");
});

it("Alt+Z holds until the setting changes, which then wins", () => {
  const setting = { wrap: true, indent: undefined };
  const watchers: (() => void)[] = [];
  const store = new EditorStore(undefined, {
    display: () => setting,
    watch: (changed) => watchers.push(changed),
  });
  expect(store.getSnapshot().wrap).toBe(true);
  store.toggleWrap();
  expect(store.getSnapshot().wrap).toBe(false);
  // Another change of the app's settings keeps Alt+Z's choice.
  for (const changed of watchers) changed();
  expect(store.getSnapshot().wrap).toBe(false);
  setting.wrap = false;
  for (const changed of watchers) changed();
  expect(store.getSnapshot().wrap).toBe(false);
  setting.wrap = true;
  for (const changed of watchers) changed();
  expect(store.getSnapshot().wrap).toBe(true);
});

it("marks each preview block with the source line it starts on, and draws no link target", () => {
  const element = document.createElement("article");
  renderMarkdown(
    element,
    [
      "# Title", // 1
      "", // 2
      "Para [site](https://example.invalid) end", // 3
      "", // 4
      "| A | B |", // 5
      "|---|---|", // 6
      "| 1 | 2 |", // 7
      "| 3 | 4 |", // 8
      "", // 9
      "- one", // 10
      "- two", // 11
      "  more", // 12
      "- [x] three", // 13
      "", // 14
      "```js", // 15
      "x()", // 16
      "```", // 17
    ].join("\r\n"),
  );
  const lines = [...element.querySelectorAll<HTMLElement>("[data-line]")].map(
    (e) => `${e.tagName.toLowerCase()}${e.className ? "." + e.className : ""}:${e.dataset["line"]}`,
  );
  expect(lines).toEqual([
    "h1:1",
    "p:3",
    "div.tm-md-table:5",
    "tr:5",
    "tr:7",
    "tr:8",
    "ul:10",
    "li:10",
    "li:11",
    "li.tm-md-task:13",
    "pre:15",
  ]);
  const link = element.querySelector(".tm-md-link");
  expect(link?.textContent).toBe("site");
  expect(element.querySelector("a, [href]")).toBeNull();
  const box = element.querySelector<HTMLInputElement>(".tm-md-task input");
  expect(box?.checked).toBe(true);
  expect(box?.disabled).toBe(true);
});

/** A 200-line source at 20 px a line, scrolled in a plain element. */
function fakeSource(): SourceScroll {
  const scroller = document.createElement("div");
  scroller.dataset["testScroll"] = "";
  scroller.style.cssText = "height:200px;overflow:auto";
  const content = document.createElement("div");
  content.style.height = `${200 * 20}px`;
  scroller.append(content);
  document.body.append(scroller);
  return {
    scroller,
    lines: () => 200,
    lineAtTop: () => scroller.scrollTop / 20 + 1,
    scrollToLine: (line) => {
      scroller.scrollTop = (line - 1) * 20;
    },
  };
}

/** A preview with a 50 px block every 10 source lines. */
function fakePreview(): HTMLElement {
  const preview = document.createElement("article");
  preview.dataset["testScroll"] = "";
  preview.style.cssText = "height:200px;overflow:auto;position:relative";
  for (let line = 1; line <= 200; line += 10) {
    const block = document.createElement("p");
    block.dataset["line"] = String(line);
    block.style.cssText = "height:50px;margin:0";
    preview.append(block);
  }
  document.body.append(preview);
  return preview;
}

it("split view follows the pane the user is in, both ways, with no echo", async () => {
  const source = fakeSource();
  const preview = fakePreview();
  const unlink = linkScroll(source, preview);
  try {
    // The source leads: line 41 is the block at 200 px.
    source.scroller.dispatchEvent(new PointerEvent("pointerenter"));
    source.scroller.scrollTop = 40 * 20;
    await expect.poll(() => preview.scrollTop).toBe(200);
    // Half way through lines 41 to 51 is half way through that block.
    source.scroller.scrollTop = 45 * 20;
    await expect.poll(() => preview.scrollTop).toBe(225);
    // The preview's own scroll event, from the sync, moved nothing back.
    await frame();
    await frame();
    expect(source.scroller.scrollTop).toBe(45 * 20);

    // The preview leads: its block at 500 px starts on line 101.
    preview.dispatchEvent(new WheelEvent("wheel"));
    preview.scrollTop = 500;
    await expect.poll(() => source.scroller.scrollTop).toBe(100 * 20);
    await frame();
    await frame();
    expect(preview.scrollTop).toBe(500);

    // Either pane at its top brings the other to its top.
    preview.scrollTop = 0;
    await expect.poll(() => source.scroller.scrollTop).toBe(0);
  } finally {
    unlink();
  }
  // Unlinked: a scroll no longer moves the other pane.
  source.scroller.dispatchEvent(new PointerEvent("pointerenter"));
  source.scroller.scrollTop = 600;
  await frame();
  await frame();
  expect(preview.scrollTop).toBe(0);
});

it("measures blocks in the preview's scroll space, wherever it is scrolled", () => {
  const preview = fakePreview();
  preview.scrollTop = 120;
  const anchors = normalize(measure(preview), 200, preview.scrollHeight);
  expect(topForLine(anchors, 21)).toBe(100);
  expect(topForLine(anchors, 191)).toBe(950);
});
