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

function fixture(t) {
  const cwd = mkdtempSync(path.join(tmpdir(), "tauminus-export-test-"));
  t.after(() => rmSync(cwd, { recursive: true, force: true }));
  execFileSync("git", ["init", "--quiet"], { cwd });
  const write = (file, source) => {
    const target = path.join(cwd, file);
    mkdirSync(path.dirname(target), { recursive: true });
    writeFileSync(target, source);
  };
  write(
    "tsconfig.json",
    '{"compilerOptions":{"module":"esnext","moduleResolution":"bundler","types":[]}}',
  );
  const scan = () => spawnSync(process.execPath, [command], { cwd, encoding: "utf8" });
  return { write, scan };
}

await test("reports an orphan even when its barrel and defining module have other consumers", (t) => {
  const { write, scan } = fixture(t);
  write("src/values.ts", "export type Row = string;\nexport const orphan = 1;\n");
  write("src/barrel.ts", 'export { type Row as PublicRow } from "./values.ts";\n');
  const consumer = 'import type { Row } from "./values.ts";\nvoid ("" as Row);\n';
  write("src/consumer.test.ts", consumer);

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

await test("resolves dynamic import consumers and rejects unknown browser paths", (t) => {
  const { write, scan } = fixture(t);
  write(
    "src/runtime.ts",
    "export const lazy = 1, direct = 2, property = 3, renamed = 4, measure = 5, orphan = 6;\n",
  );
  write("e2e/fixtures/list-performance.ts", 'export * from "../../src/runtime.ts";\n');
  write("src/destructured.ts", "export const used = 1, unused = 2;\n");
  write("src/then.ts", "export const used = 1, unused = 2;\n");
  write("src/types.ts", "export type Used = number;\nexport type Unused = string;\n");
  write(
    "e2e/dynamic.spec.ts",
    `declare const page: {
  evaluate<T>(run: (arg: T) => unknown, arg: T): Promise<unknown>;
};
const entry = "/src/runtime.ts";
const { used } = await import("../src/destructured.ts");
void import("../src/then.ts").then((module) => module.used);
void (used as import("../src/types.ts").Used);
void import("@/runtime.ts").then(({ lazy }) => lazy);
void page.evaluate(async (path: string) => (await import(path)).direct, entry);
void page.evaluate(async (paths) => (await import(paths.module)).property, { module: entry });
void page.evaluate(async ({ module: path }: { module: string }) => {
  const api = await import(path);
  return api.renamed;
}, { module: entry });
const benchmark = "/list-performance.js";
void (await import(benchmark)).measure;
`,
  );
  const bundle =
    'const url = "data:text/javascript;base64," + btoa("export default 1");\nvoid import(url);\n';
  write("src/bundle.test.ts", bundle);
  const resolved = scan();
  assert.equal(resolved.status, 1, resolved.stderr);
  assert.deepEqual(resolved.stderr.trim().split(/\r?\n/u), [
    "src/destructured.ts:1 unused",
    "src/runtime.ts:1 orphan",
    "src/then.ts:1 unused",
    "src/types.ts:2 Unused",
  ]);
  assert.match(resolved.stdout, /12 handwritten exports \(4 unused\)/u);

  write("src/bundle.test.ts", bundle.replace("data:text/javascript;base64,", "/src/"));
  const unknown = scan();
  assert.equal(unknown.status, 1, unknown.stderr);
  assert.match(unknown.stderr, /bundle\.test\.ts: unresolved dynamic import import\(url\)/u);
});
