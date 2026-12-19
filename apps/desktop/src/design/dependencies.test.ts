// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readdirSync, readFileSync } from "node:fs";
import { join, posix } from "node:path";

import { normalizePath, parseSync } from "vite";
import { expect, test } from "vitest";

function requests(file: string, source: string) {
  const { module, errors } = parseSync(file, source);
  if (errors.length) throw new Error(`Cannot parse ${file}: ${errors[0]?.message}`);
  const paths = module.staticImports.map((item) => item.moduleRequest.value);
  for (const item of module.staticExports) {
    for (const entry of item.entries) {
      if (entry.moduleRequest) paths.push(entry.moduleRequest.value);
    }
  }
  for (const { moduleRequest } of module.dynamicImports) {
    const literal = source.slice(moduleRequest.start, moduleRequest.end);
    if (!/^(['"`])[^'"\\$`]+\1$/u.test(literal)) {
      // Build tests load the generated bundle URL at runtime.
      if (file === "features/editor/bundle.test.ts" && literal === "url") continue;
      throw new Error(`Computed import in ${file}`);
    }
    paths.push(literal.slice(1, -1));
  }
  return paths;
}

function imports(file: string, source: string) {
  return requests(file, source).flatMap((path) => {
    if (path.startsWith("@tauri-apps/")) throw new Error(`${file} imports ${path}`);
    if (!path.startsWith(".") && !path.startsWith("@/") && !path.startsWith("/")) return [];
    const target = path.startsWith("@/")
      ? posix.normalize(path.slice(2))
      : posix.join(posix.dirname(file), path);
    if (!target.startsWith("design/") || path.startsWith("/") || /[/-]stores?[./-]/u.test(target))
      throw new Error(`${file} imports ${path}`);
    return [target];
  });
}

function checkGraph(sources: Map<string, string>) {
  const checked = new Set<string>();
  const stack = new Set<string>();
  function visit(file: string) {
    if (checked.has(file)) return;
    if (stack.has(file)) throw new Error(`Cycle: ${[...stack, file].join(" -> ")}`);
    stack.add(file);
    const source = sources.get(file);
    if (source === undefined) throw new Error(`Unexpected design dependency: ${file}`);
    for (const target of imports(file, source)) visit(target);
    stack.delete(file);
    checked.add(file);
  }
  for (const file of sources.keys()) visit(file);
}

test("shared controls form an acyclic graph inside design", () => {
  const sources = new Map<string, string>();
  for (const name of readdirSync(import.meta.dirname, { recursive: true, encoding: "utf8" })) {
    if (
      !/\.tsx?$/u.test(name) ||
      /(?:\.test|test-support|select-testing|gallery)\.tsx?$/u.test(name)
    )
      continue;
    sources.set(
      `design/${normalizePath(name)}`,
      readFileSync(join(import.meta.dirname, name), "utf8"),
    );
  }
  expect(() => checkGraph(sources)).not.toThrow();
});

test.each([
  'import type { Shell } from "@/app/shell.ts";',
  'export * from "../features/hosts/index.ts";',
  'import("./nested/../../ipc/index.ts");',
  'import "./session-store.ts";',
  'import "@tauri-apps/api/core";',
  "import(name);",
])("rejects %s", (source) => {
  expect(() => imports("design/control.ts", source)).toThrow(/import/u);
});

test("allows shared leaves and detects a cycle through a re-export", () => {
  const sources = new Map([
    ["design/index.ts", 'export * from "./control.ts"; import "./tokens.ts";'],
    ["design/control.ts", 'import "react"; import("@/design/tokens.ts");'],
    ["design/tokens.ts", ""],
  ]);
  expect(() => checkGraph(sources)).not.toThrow();
  sources.set("design/tokens.ts", 'import "./index.ts";');
  expect(() => checkGraph(sources)).toThrow(/Cycle/u);
});

// Catppuccin file glyphs and brand marks are local assets. The desktop
// registry is the only consumer of an external control icon package.
const approved = "@hugeicons/core-free-icons";
const registry = "design/icons.tsx";
function checkIconPackage(file: string, request: string) {
  if (/^(?:\.|\/|@\/)/u.test(request)) return;
  const name = request
    .split("/")
    .slice(0, request.startsWith("@") ? 2 : 1)
    .join("/");
  if (
    !/(?:^|[-/@])(?:icons?|mdi|lucide|phosphor|fontawesome|fortawesome|heroicons|hugeicons|octicons|iconify|tabler|feather|bootstrap-icons|remixicon)(?:[-/]|$)/iu.test(
      name,
    )
  )
    return;
  if (request === approved && (file === registry || file === "package.json")) return;
  throw new Error(file + " uses unapproved icon dependency " + request);
}

function checkManifest(manifest: Record<string, Record<string, string>>) {
  for (const section of [
    "dependencies",
    "devDependencies",
    "optionalDependencies",
    "peerDependencies",
  ]) {
    for (const [name, version] of Object.entries(manifest[section] ?? {})) {
      checkIconPackage("package.json", name);
      const alias = /^npm:((?:@[^/]+\/)?[^@]+)/u.exec(version)?.[1];
      if (alias) checkIconPackage("npm alias " + name, alias);
    }
  }
}

function checkIcons(file: string, source: string) {
  for (const request of requests(file, source)) checkIconPackage(file, request);
}

const src = join(import.meta.dirname, "..");
const modules = readdirSync(src, { recursive: true, encoding: "utf8" })
  .filter((name) => /\.tsx?$/u.test(name))
  .map((name) => [normalizePath(name), readFileSync(join(src, name), "utf8")] as const);
test("desktop dependencies use the approved icon family only through the registry", () => {
  expect(() => {
    checkManifest(JSON.parse(readFileSync(join(src, "..", "package.json"), "utf8")));
    for (const [file, source] of modules) checkIcons(file, source);
  }).not.toThrow();
});

test.each([
  'import "@hugeicons/core-free-icons";',
  'export { X } from "@phosphor-icons/react";',
  'import("lucide-react");',
  'import { mdiPlus } from "@mdi/js";',
  'import * as Icons from "react-icons/fa";',
  'import { X } from "@tabler/icons-react";',
])("blocks icon registry bypass and third-party families in %s", (source) => {
  expect(() => checkIcons("features/toolbar.tsx", source)).toThrow(/icon dependency/u);
});

test("the registry may use Hugeicons and features may use local marks", () => {
  expect(() =>
    checkIcons(registry, 'import { Add01Icon } from "@hugeicons/core-free-icons";'),
  ).not.toThrow();
  expect(() =>
    checkIcons(
      "features/toolbar.tsx",
      'import { X } from "@/design/icons.tsx"; import "./brand.svg";',
    ),
  ).not.toThrow();
  expect(() => checkIcons(registry, 'import "lucide-react";')).toThrow(/icon dependency/u);
  expect(() => checkManifest({ dependencies: { [approved]: "4.5.0" } })).not.toThrow();
  expect(() => checkManifest({ dependencies: { "@phosphor-icons/react": "1" } })).toThrow(
    /icon dependency/u,
  );
  expect(() =>
    checkManifest({ dependencies: { glyphs: "npm:@hugeicons/core-free-icons@4" } }),
  ).toThrow(/icon dependency/u);
  expect(() => checkManifest({ dependencies: { "@mdi/react": "1" } })).toThrow(/icon dependency/u);
  expect(() => checkManifest({ dependencies: { glyphs: "npm:@mdi/js@7" } })).toThrow(
    /icon dependency/u,
  );
  expect(() => checkManifest({ devDependencies: { glyphs: "npm:lucide-react@1" } })).toThrow(
    /icon dependency/u,
  );
});
