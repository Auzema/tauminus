// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, test } from "vitest";

import { detectIndent, indentLabel, languageOf } from "./languages.ts";

describe("languageOf", () => {
  test.each([
    ["src/app.ts", "TypeScript"],
    ["src/App.tsx", "TypeScript JSX"],
    ["vite.config.mjs", "JavaScript"],
    ["main.py", "Python"],
    ["src/lib.rs", "Rust"],
    ["cmd/main.go", "Go"],
    ["scripts/build.sh", "Shell"],
    [".zshrc", "Shell"],
    ["package.json", "JSON"],
    [".github/workflows/ci.yml", "YAML"],
    ["Cargo.toml", "TOML"],
    ["docs/README.MD", "Markdown"],
    ["site/style.css", "CSS"],
    ["index.html", "HTML"],
    ["db/schema.sql", "SQL"],
  ])("%s is %s", (path, label) => {
    expect(languageOf(path).label).toBe(label);
  });

  test.each([
    "Makefile",
    ".env",
    "notes",
    "archive.tar.gz",
    "x.constructor",
    "x.toString",
    "dir.ts/README",
  ])("%s is plain text", (path) => {
    expect(languageOf(path)).toEqual({ id: "plain", label: "Plain text" });
  });
});

describe("detectIndent", () => {
  test("reads the step a file indents by, past a one-column comment margin", () => {
    const text = "/**\n * Doc.\n */\nfunction a() {\n    if (b) {\n        c();\n    }\n}\n";
    expect(detectIndent(text, "typescript")).toEqual({ tabs: false, width: 4 });
  });

  test("keeps a one-column indent, which only comment margins do not count as", () => {
    expect(detectIndent("a:\n b:\n  c: 1\n d: 2\ne: 3\n", "yaml")).toEqual({
      tabs: false,
      width: 1,
    });
    // A block comment's margin would tie with the code's step: it counts for nothing.
    const doc = "/**\n * a\n * b\n */\nx {\n    y;\n}\n";
    expect(detectIndent(doc, "typescript")).toEqual({ tabs: false, width: 4 });
    // A glob in a string opens no comment, and the lines after it still count.
    const globs = '{\n "include": ["src/**/*.ts"],\n "a": {\n  "b": 1\n }\n}\n';
    expect(detectIndent(globs, "json")).toEqual({ tabs: false, width: 1 });
    // A Markdown list item that starts with `*` is an indent.
    expect(detectIndent("* a\n * b\n * c\n* d\n", "markdown")).toEqual({ tabs: false, width: 1 });
  });

  test("takes tabs when more lines start with one", () => {
    expect(detectIndent("func a() {\n\tb()\n\tc()\n}\n", "go")).toEqual({ tabs: true, width: 4 });
  });

  test("a file with no indented line takes its language's usual indent", () => {
    expect(detectIndent("a = 1\n", "python")).toEqual({ tabs: false, width: 4 });
    expect(detectIndent("", "go")).toEqual({ tabs: true, width: 4 });
    expect(detectIndent("{}", "json")).toEqual({ tabs: false, width: 2 });
  });

  test("on a tie takes the smaller step", () => {
    expect(detectIndent("a:\n  b:\n      c\n", "yaml")).toEqual({ tabs: false, width: 2 });
  });

  test("reads at most the first 2000 lines", () => {
    const head = "a {\n  b\n}\n".repeat(700);
    const tail = "a {\n    b\n}\n".repeat(2000);
    expect(detectIndent(head + tail, "css")).toEqual({ tabs: false, width: 2 });
  });

  test("labels", () => {
    expect(indentLabel({ tabs: false, width: 2 })).toBe("Spaces: 2");
    expect(indentLabel({ tabs: true, width: 4 })).toBe("Tabs");
  });
});
