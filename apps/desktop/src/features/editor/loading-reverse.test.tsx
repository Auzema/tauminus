// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// loading.test.tsx with the files backwards: a loader that also imports a
// package that comes before it there is caught here (see loading-support.tsx).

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

it("loads each language on its first file, in the reverse order", async () => {
  // The editor chunk and each language package, once.
  expect(await checkFirstUse(loaded, IN_ORDER.toReversed())).toHaveLength(13);
});
