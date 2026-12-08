// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { EditorState } from "@codemirror/state";
import type * as SearchModule from "@codemirror/search";
import { EditorView } from "@codemirror/view";
import { afterEach, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";

import { documentSearch } from "./search.ts";

type Search = typeof SearchModule;
const views: EditorView[] = [];

function setup() {
  let resolve!: (module: Search) => void;
  const pending = new Promise<Search>((done) => {
    resolve = done;
  });
  const load = vi.fn<() => Promise<Search>>(() => pending);
  const createState = (doc: string) =>
    EditorState.create({
      doc,
      extensions: [EditorState.allowMultipleSelections.of(true), documentSearch(load)],
    });
  const view = new EditorView({ parent: document.body, state: createState("apple pear apple") });
  views.push(view);
  view.focus();
  return {
    view,
    load,
    createState,
    ready: async () => resolve(await import("@codemirror/search")),
  };
}

afterEach(() => {
  for (const view of views.splice(0)) view.destroy();
});

it("keeps the first letters typed into Find while the native panel loads", async () => {
  const { view, load, ready } = setup();
  expect(load).not.toHaveBeenCalled();
  await userEvent.keyboard("{Control>}f{/Control}pear");
  expect(load).toHaveBeenCalledOnce();
  expect(view.state.doc.toString()).toBe("apple pear apple");
  const find = page.getByRole("textbox", { name: "Find" });
  await expect.element(find).toHaveValue("pear");
  await ready();
  await expect.element(page.getByRole("button", { name: "next", exact: true })).toBeVisible();
  await expect.element(find).toHaveValue("pear");
  await expect.element(find).toHaveFocus();
  await userEvent.keyboard("{Enter}");
  expect(view.state.sliceDoc(view.state.selection.main.from, view.state.selection.main.to)).toBe(
    "pear",
  );
});

it("highlights matches for a real selection without a search shortcut", async () => {
  const { view, load, ready } = setup();
  expect(load).not.toHaveBeenCalled();
  view.dispatch({ selection: { anchor: 0, head: 5 } });
  await ready();
  await expect.poll(() => view.dom.querySelector(".cm-selectionMatch")?.textContent).toBe("apple");
});

it("drops pending search for a document replaced in the same view", async () => {
  const { view, createState, ready } = setup();
  await userEvent.keyboard("{Control>}f{/Control}pear");
  view.setState(createState("replacement"));
  await ready();
  await new Promise(requestAnimationFrame);
  expect(view.dom.querySelector("input")).toBeNull();
  expect(view.state.doc.toString()).toBe("replacement");
});

it("moves to the result when Enter arrives before the search module", async () => {
  const { view, ready } = setup();
  await userEvent.keyboard("{Control>}f{/Control}pear{Enter}");
  await ready();
  await expect.poll(() => view.state.selection.main.from).toBe(6);
  expect(view.state.selection.main.to).toBe(10);
});

it("keeps Go to line input while loading", async () => {
  const { view, ready } = setup();
  view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: "one\ntwo\nthree" } });
  await userEvent.keyboard("{Control>}{Alt>}g{/Alt}{/Control}3{Enter}");
  await ready();
  await expect.poll(() => view.state.doc.lineAt(view.state.selection.main.head).number).toBe(3);
});

it("keeps focus in the editor when Escape cancels pending Find", async () => {
  const { view, ready } = setup();
  await userEvent.keyboard("{Control>}f{/Control}pear{Escape}");
  await ready();
  await new Promise(requestAnimationFrame);
  expect(view.hasFocus).toBe(true);
  expect(view.dom.querySelector("input")).toBeNull();
  expect(view.state.doc.toString()).toBe("apple pear apple");
});

it("applies two early Mod-d commands in the same order as the native keymap", async () => {
  const { view, ready } = setup();
  const { selectNextOccurrence } = await import("@codemirror/search");
  const reference = new EditorView({
    state: EditorState.create({
      doc: view.state.doc,
      extensions: EditorState.allowMultipleSelections.of(true),
    }),
  });
  views.push(reference);
  selectNextOccurrence(reference);
  selectNextOccurrence(reference);
  await userEvent.keyboard("{Control>}dd{/Control}");
  await ready();
  await expect
    .poll(() => view.state.selection.toJSON())
    .toEqual(reference.state.selection.toJSON());
});

it.each(["move the caret", "leave the editor"])(
  "abandons an early Mod-d when I %s",
  async (action) => {
    const { view, ready } = setup();
    await userEvent.keyboard("{Control>}d{/Control}");
    if (action === "move the caret") {
      view.dispatch({ selection: { anchor: 7 } });
    } else {
      const button = document.createElement("button");
      view.dom.after(button);
      button.focus();
      button.remove();
    }
    const before = view.state.selection.toJSON();
    await ready();
    await new Promise(requestAnimationFrame);
    expect(view.state.selection.toJSON()).toEqual(before);
  },
);
