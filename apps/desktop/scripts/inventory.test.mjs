// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, readFileSync, statSync, writeFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import test from "node:test";
import { marked } from "marked";
import { check, inventory } from "./inventory.mjs";

void test("inventory tracks aliases, private components, test references and drift", (t) => {
  const root = mkdtempSync(path.join(tmpdir(), "desktop-inventory-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  mkdirSync(path.join(root, "src/design"), { recursive: true });
  function write(file, source) {
    writeFileSync(path.join(root, file), source);
  }
  write(
    "tsconfig.json",
    JSON.stringify({ compilerOptions: { jsx: "preserve" }, include: ["src"] }),
  );
  write("src/design/Button.tsx", "export function Button(){return <button/>}");
  write("src/design/index.ts", 'export { Button } from "./Button";');
  write("src/design/audit.ts", "export function testAudit(){}");
  write("src/design/gallery.tsx", "function Gallery(){return null}");
  write("src/design/test-support.tsx", "function TestOnly(){return null}");
  write("src/design/Button.test.tsx", 'import {Button} from "./Button"; const test = <Button/>;');
  write(
    "src/app.tsx",
    'import {Button as Save} from "./design/index"; const Row = memo(()=> <Save/>); export function App(){return <Row/>}',
  );
  write(
    "src/design/menu.ts",
    "export interface MenuProps {} export function useMenu(){} export const DELAY = 350;",
  );
  write("src/vendor.ts", "export type IconProps = {size: number};");
  write(
    "src/design/icons.tsx",
    'import type {IconProps} from "../vendor"; export type {IconProps};',
  );
  write(
    "src/tree.tsx",
    'import {useMenu as open, type MenuProps} from "./design/menu"; import type {IconProps} from "./design/icons"; export function Tree(p: MenuProps & IconProps){open(); return null}',
  );
  const expected = inventory(root);
  assert.match(expected, /#useMenu .*hook @\/design\/menu.ts.*tree.tsx/);
  assert.match(expected, /#MenuProps .*type @\/design\/menu.ts.*tree.tsx/);
  assert.match(expected, /#IconProps .*type @\/design\/icons.tsx.*tree.tsx/);
  assert.match(expected, /#DELAY .*utility @\/design\/menu.ts/);
  assert.doesNotMatch(expected, /#Button .*tree.tsx/);
  assert.equal(expected.match(/#Button /g).length, 1);
  assert.doesNotMatch(expected, /Gallery|TestOnly|testAudit/);
  assert.match(expected, /#Row .*private to this module.*app.tsx/);
  assert.match(
    expected,
    /#Button .*@\/design\/Button.tsx.*app.tsx.*Button.test.tsx.*Static references/,
  );
  const file = path.join(root, "inventory.md");
  write("inventory.md", expected);
  check(file, inventory(root));
  write("src/app.tsx", "export function App(){return null}");
  assert.throws(() => check(file, inventory(root)), /Stale component inventory/);
});

void test("inventory requires both same-stem TS and TSX roots, including tests", (t) => {
  const root = mkdtempSync(path.join(tmpdir(), "desktop-inventory-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  mkdirSync(path.join(root, "src"));
  const write = (name, text) => writeFileSync(path.join(root, name), text);
  write("src/frame.ts", "export const width = 200;");
  write("src/Frame.tsx", "export function Frame(){return null}");
  write("src/Frame.test.ts", "export const widthTest = true;");
  write("src/Frame.test.tsx", 'import {Frame} from "./Frame.tsx"; const view = <Frame/>;');
  const config = { compilerOptions: { jsx: "preserve" }, include: ["src"] };
  write("tsconfig.json", JSON.stringify(config));
  assert.throws(() => inventory(root), /Missing TypeScript root src\/Frame(\.test)?\.tsx/);
  write(
    "tsconfig.json",
    JSON.stringify({ ...config, files: ["src/Frame.tsx", "src/Frame.test.tsx"] }),
  );
  assert.match(inventory(root), /#Frame .*Frame.test.tsx/);
});

void test("inventory lists a component once when files and include both name it", (t) => {
  const root = mkdtempSync(path.join(tmpdir(), "desktop-inventory-"));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  mkdirSync(path.join(root, "src"));
  const write = (name, text) => writeFileSync(path.join(root, name), text);
  write("src/frame.ts", "export const width = 200;");
  write("src/Frame.tsx", "export function Frame(){return null}");
  write(
    "tsconfig.json",
    JSON.stringify({
      compilerOptions: { jsx: "preserve" },
      files: ["src/Frame.tsx"],
      include: ["src"],
    }),
  );
  assert.equal(inventory(root).match(/#Frame /g).length, 1);
});

// Parse the same Markdown links a reader follows, including table cells and
// reference links. Code samples and the remote issue are outside this check.
const docs = path.resolve(import.meta.dirname, "../../../docs");
function guideLinks(source) {
  const tokens = marked.lexer(source);
  void marked.walkTokens(tokens, (token) => {
    if (token.type !== "link" && token.type !== "image") return;
    const { href } = token;
    if (/^https?:/u.test(href)) return;
    const [file] = href.split(/[?#]/u);
    if (!file) return;
    const target = path.resolve(docs, decodeURIComponent(file));
    assert.ok(statSync(target, { throwIfNoEntry: false }), "Missing guide reference " + href);
  });
  return tokens;
}

function links(cell) {
  return cell.tokens.filter((item) => item.type === "link").map((item) => item.href);
}

function taskRows(tokens) {
  const streams = new Set();
  for (const token of tokens) {
    if (token.type !== "table" || token.header[0].text !== "Task and caller") continue;
    for (const [caller, , tests] of token.rows) {
      const id = /^W0[2-9]\b/u.exec(caller.text)?.[0];
      if (id) streams.add(id);
      const sources = links(caller);
      assert.ok(
        sources.length > 0 &&
          sources.every((file) =>
            /^\.\.\/apps\/desktop\/src\/(?!.*\.test\.)[^#]+\.tsx?(?:#.*)?$/u.test(file),
          ),
        "Missing production caller for " + caller.text,
      );
      const cases = links(tests);
      assert.ok(
        cases.length > 0 &&
          cases.every((file) =>
            /^\.\.\/apps\/desktop\/(?:src\/.+\.test|e2e\/.+\.spec)\.tsx?(?:#.*)?$/u.test(file),
          ),
        "Missing test for " + caller.text,
      );
    }
  }
  return streams;
}

void test("design guides resolve locally and each workstream points to production callers and tests", () => {
  for (const file of ["design.md", "design-controls.md", "desktop-review.md", "desktop-tasks.md"]) {
    const tokens = guideLinks(readFileSync(path.join(docs, file), "utf8"));
    if (file === "desktop-tasks.md") {
      assert.deepEqual(
        taskRows(tokens),
        new Set(["W02", "W03", "W04", "W05", "W06", "W07", "W08", "W09"]),
      );
    }
  }
});

void test("guide checks detect moved files and references in the wrong column", () => {
  const row =
    "| Task and caller | Steps | Test |\n|---|---|---|\n| W08 [Add host](../apps/desktop/src/features/hosts/AddHostDialog.tsx) | Open | [Add host](../apps/desktop/e2e/add-host.spec.ts) |";
  assert.deepEqual(taskRows(guideLinks(row)), new Set(["W08"]));
  assert.throws(
    () => guideLinks(row.replace("add-host.spec", "missing.spec")),
    /Missing guide reference/,
  );
  assert.throws(
    () =>
      taskRows(
        guideLinks(row.replace("src/features/hosts/AddHostDialog.tsx", "e2e/add-host.spec.ts")),
      ),
    /Missing production caller/,
  );
  assert.throws(
    () =>
      taskRows(
        guideLinks(row.replace("e2e/add-host.spec.ts", "src/features/hosts/AddHostDialog.tsx")),
      ),
    /Missing test/,
  );
});

void test("rebuild dependency tables match the lockfiles", () => {
  const root = path.dirname(docs);
  const read = (file) => readFileSync(path.join(root, file), "utf8");
  const architecture = read("docs/architecture.md");
  const cargo = new Set();
  for (const block of read("Cargo.lock").split("[[package]]").slice(1)) {
    const name = /^name = "(.+)"$/mu.exec(block)?.[1];
    const version = /^version = "(.+)"$/mu.exec(block)?.[1];
    if (/^source = /mu.test(block)) cargo.add(`${name}@${version}`);
  }

  const pnpm = new Set();
  for (const [, packages] of read("pnpm-lock.yaml").matchAll(/^packages:(.*?)^snapshots:/gmsu)) {
    for (const [, pair] of packages.matchAll(/^  '?([^'\s]+@[^'\s]+)'?:/gmu)) pnpm.add(pair);
  }

  for (const [language, locked] of Object.entries({ Rust: cargo, JavaScript: pnpm })) {
    const section = architecture
      .split(`<summary>${language} packages (`)[1]
      ?.split("</details>")[0];
    assert.ok(section, `Missing ${language} inventory`);
    const rows = Array.from(section.matchAll(/^\| `([^`]+)` \|/gmu), (match) => match[1]);
    assert.equal(rows.length, Number(section.split(")")[0]), `${language} package count`);
    assert.equal(new Set(rows).size, rows.length, `Duplicate ${language} row`);
    assert.deepEqual(
      rows.filter((pair) => !locked.has(pair)),
      [],
      `Unlocked ${language} packages`,
    );
  }
});
