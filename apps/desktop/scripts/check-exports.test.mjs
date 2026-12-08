// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";

const command = fileURLToPath(new URL("./check-exports.mjs", import.meta.url));

test("reports an orphan even when its barrel and defining module have other consumers", (t) => {
  const cwd = mkdtempSync(path.join(tmpdir(), "tauminus-export-test-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  execFileSync("git", ["init", "--quiet"], { cwd });
  mkdirSync(path.join(cwd, "src"));
  const write = (file, source) => writeFileSync(path.join(cwd, file), source);
  write(
    "tsconfig.json",
    '{"compilerOptions":{"module":"esnext","moduleResolution":"bundler","types":[]}}',
  );
  write("src/values.ts", "export type Row = string;\nexport const orphan = 1;\n");
  write("src/barrel.ts", 'export { type Row as PublicRow } from "./values.ts";\n');
  const consumer = 'import type { Row } from "./values.ts";\nvoid ("" as Row);\n';
  write("src/consumer.test.ts", consumer);

  const scan = () => spawnSync(process.execPath, [command], { cwd, encoding: "utf8" });
  const before = scan();
  assert.equal(before.status, 1, before.stderr);
  assert.deepEqual(before.stderr.trim().split(/\r?\n/u), [
    "src/barrel.ts:1 PublicRow",
    "src/values.ts:2 orphan",
  ]);

  write(
    "src/consumer.test.ts",
    consumer +
      [
        'import type * as api from "./barrel.ts";',
        'import { orphan as value } from "./values.ts";',
        "void (String(value) as api.PublicRow);",
      ].join("\n"),
  );
  const after = scan();
  assert.equal(after.status, 0, after.stderr);
  assert.match(after.stdout, /3 handwritten exports \(0 unused\)/u);
  write("src/runtime.ts", 'export { orphan as forwardedValue } from "./values.ts";\n');
  write("src/outer.ts", 'export * from "./barrel.ts";\nexport * from "./runtime.ts";\n');
  write(
    "src/consumer.test.ts",
    [
      'import type { PublicRow } from "./outer.ts";',
      'import * as runtime from "./runtime.ts";',
      "const alias = runtime;",
      "void (String(alias.forwardedValue) as PublicRow);",
    ].join("\n"),
  );
  const starred = scan();
  assert.equal(starred.status, 1, starred.stderr);
  assert.equal(starred.stderr.trim(), "src/outer.ts forwardedValue");
});
