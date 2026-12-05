// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// When each chunk loads, as the app runs. bundle.test.ts checks the built
// chunk graph; this checks that a loader runs only on first use, loads its
// own package and gives its grammar. loading-reverse.test.tsx runs the same
// files backwards (see loading-support.tsx).

import "@/app/styles.css";
import { afterEach, expect, it, vi } from "vitest";

import { IN_ORDER, checkFirstUse, disposeShells } from "./loading-support.tsx";

const loaded = vi.hoisted(() => [] as string[]);

// One per chunk loaded with import(): the editor's, and each language's.
vi.mock("./codemirror.ts", async (original) => {
  loaded.push("editor");
  return await original();
});
vi.mock("@codemirror/lang-javascript", async (original) => {
  loaded.push("javascript");
  return await original();
});
vi.mock("@codemirror/lang-python", async (original) => {
  loaded.push("python");
  return await original();
});
vi.mock("@codemirror/lang-rust", async (original) => {
  loaded.push("rust");
  return await original();
});
vi.mock("@codemirror/lang-go", async (original) => {
  loaded.push("go");
  return await original();
});
vi.mock("@codemirror/lang-json", async (original) => {
  loaded.push("json");
  return await original();
});
vi.mock("@codemirror/lang-yaml", async (original) => {
  loaded.push("yaml");
  return await original();
});
vi.mock("@codemirror/lang-markdown", async (original) => {
  loaded.push("markdown");
  return await original();
});
vi.mock("@codemirror/lang-css", async (original) => {
  loaded.push("css");
  return await original();
});
vi.mock("@codemirror/lang-html", async (original) => {
  loaded.push("html");
  return await original();
});
vi.mock("@codemirror/lang-sql", async (original) => {
  loaded.push("sql");
  return await original();
});
vi.mock("@codemirror/legacy-modes/mode/shell", async (original) => {
  loaded.push("shell");
  return await original();
});
vi.mock("@codemirror/legacy-modes/mode/toml", async (original) => {
  loaded.push("toml");
  return await original();
});

afterEach(disposeShells);

it("loads the editor on the first open, and each language on its first file", async () => {
  // The editor chunk and each language package, once.
  expect(await checkFirstUse(loaded, IN_ORDER)).toHaveLength(13);
});
