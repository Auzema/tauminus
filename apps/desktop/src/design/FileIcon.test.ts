// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readdirSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "vitest";
import { fileMark } from "./FileIcon.tsx";

const examples = {
  "main.ts": "typescript",
  "main.test.ts": "typescript-test",
  "main.TSX": "typescript-react",
  "app.mjs": "javascript",
  "app.spec.jsx": "javascript-test",
  "app.jsx": "javascript-react",
  "index.json": "json",
  "README.md": "markdown",
  "hosts.csv": "csv",
  ".env.local": "config",
  id_ed25519: "key",
  "id_ed25519.pub": "_file",
  "backup.tgz": "zip",
  "logo.png": "image",
  "a.unknown": "_file",
  "x.constructor": "_file",
  "lib.rs": "rust",
  "run.py": "python",
  "start.sh": "bash",
  "main.go": "go",
  "lib.h": "c",
  "lib.cpp": "cpp",
  "App.java": "java",
  "spec.rb": "ruby",
  "index.php": "php",
  "index.html": "html",
  "index.css": "css",
  "note.txt": "text",
  "app.log": "log",
  "doc.pdf": "pdf",
  "app.exe": "binary",
};

test.each(Object.entries(examples))("resolves %s", (name, glyph) => {
  expect(fileMark(name).glyph).toBe(glyph);
});

test("ships exactly the exercised file marks", () => {
  const files = readdirSync(join(import.meta.dirname, "../../public/file-icons"));
  expect(new Set(files)).toEqual(new Set(Object.values(examples).map((name) => name + ".svg")));
});
