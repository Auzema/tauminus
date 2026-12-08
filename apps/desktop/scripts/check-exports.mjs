// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { execFileSync } from "node:child_process";
import { existsSync, mkdtempSync, rmSync, rmdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
// These unstable APIs match the desktop TypeScript 7.0.2 pin. Recheck them on upgrades.
import { SyntaxKind as K } from "typescript/unstable/ast";
import { API } from "typescript/unstable/sync";

function references(checker, name) {
  return checker
    .getReferencedSymbolsForNode(name, name.getStart())
    .flatMap((group) => group.references);
}

function members(checker, expression) {
  const type = checker.getTypeAtLocation(expression);
  return (type?.types ?? [type]).map((part) => part?.value).filter((v) => typeof v === "string");
}

// Playwright serializes evaluate's second argument into the browser callback.
function browserPath(project, expression) {
  const { checker } = project;
  const literal = (node) => node && checker.getTypeAtLocation(node)?.value;
  const value = literal(expression);
  if (typeof value === "string") return value;
  const decl = checker
    .getSymbolAtLocation(expression.name ?? expression)
    ?.declarations[0]?.resolve(project);
  // The production grammar test imports an in-memory bundle via a data URL.
  if (
    decl?.initializer?.kind === K.BinaryExpression &&
    decl.initializer.left.text?.startsWith("data:")
  ) {
    return decl.initializer.left.text;
  }
  if (decl?.kind === K.PropertyAssignment) return literal(decl.initializer);
  const parameter = decl?.kind === K.BindingElement ? decl.parent.parent : decl;
  if (parameter?.kind !== K.Parameter) return undefined;
  const callback = parameter.parent;
  const call = callback.parent;
  if (call.expression?.name?.text !== "evaluate" || call.arguments[0] !== callback)
    return undefined;
  const argument = call.arguments[1];
  if (decl === parameter) return literal(argument);
  const key = (decl.propertyName ?? decl.name).text;
  return literal(argument?.properties?.find((prop) => prop.name?.text === key)?.initializer);
}

function scan(project, desktop) {
  const { program, checker } = project;
  const sources = project.rootFiles.map((file) => program.getSourceFile(file));
  const rootPaths = new Set(sources.map((source) => source.path));
  const modules = new Map();
  const byPath = new Map();
  for (const source of sources) {
    const file = path.relative(desktop, source.fileName).split(path.sep).join("/");
    const symbol = checker.getSymbolAtLocation(source);
    if (!symbol) continue;
    const mod = { file, source, symbol, used: new Set(), stars: [] };
    modules.set(symbol.id, mod);
    byPath.set(file, mod);
  }

  function markBinding(mod, binding, seen = new Set()) {
    if (seen.has(binding)) return;
    seen.add(binding);
    if (binding.kind === K.ObjectBindingPattern) {
      for (const element of binding.elements)
        mod.used.add((element.propertyName ?? element.name).text);
      return;
    }
    // A namespace import consumes the properties read from it, including type names.
    for (const ref of references(checker, binding)) {
      const node = ref.resolve(project);
      const parent = node.parent;
      if (parent.kind === K.PropertyAccessExpression && parent.expression === node)
        mod.used.add(parent.name.text);
      if (parent.kind === K.QualifiedName && parent.left === node) mod.used.add(parent.right.text);
      if (parent.kind === K.ElementAccessExpression && parent.expression === node) {
        for (const name of members(checker, parent.argumentExpression)) mod.used.add(name);
      }
      if (parent.kind === K.VariableDeclaration && parent.initializer === node) {
        markBinding(mod, parent.name, seen);
      }
    }
  }

  for (const source of sources) {
    const owner = modules.get(checker.getSymbolAtLocation(source)?.id);
    for (const statement of source.statements) {
      if (!statement.moduleSpecifier) continue;
      const mod = modules.get(checker.getSymbolAtLocation(statement.moduleSpecifier)?.id);
      if (!mod || mod.source === source) continue;
      if (owner && statement.kind === K.ExportDeclaration && !statement.exportClause)
        owner.stars.push(mod);
      if (statement.importClause?.name) mod.used.add("default");
      const binding = statement.importClause?.namedBindings ?? statement.exportClause;
      if (binding?.elements) {
        for (const spec of binding.elements) mod.used.add((spec.propertyName ?? spec.name).text);
      } else if (binding?.kind === K.NamespaceImport) {
        markBinding(mod, binding.name);
      }
    }

    function visit(node) {
      // The grammar transform emits this runtime import into Vite's generated modules.
      if (
        source === byPath.get("scripts/grammar-tables.ts")?.source &&
        node.kind === K.StringLiteral
      ) {
        const emitted = /^import\s*\{\s*([\w$]+)\s*\}\s*from\s*$/u.exec(node.text);
        if (emitted) byPath.get("src/features/editor/grammar-tables.ts")?.used.add(emitted[1]);
      }
      if (node.kind === K.ImportType && node.qualifier) {
        const mod = modules.get(checker.getSymbolAtLocation(node.argument?.literal)?.id);
        let qualifier = node.qualifier;
        while (qualifier.left) qualifier = qualifier.left;
        mod?.used.add(qualifier.text);
      }
      if (node.kind === K.CallExpression && node.expression.kind === K.ImportKeyword) {
        const argument = node.arguments[0];
        const spec =
          argument.kind === K.StringLiteral ? argument.text : browserPath(project, argument);
        let mod = modules.get(checker.getSymbolAtLocation(argument)?.id);
        if (spec?.startsWith("/src/")) mod = byPath.get(spec.slice(1));
        if (spec?.startsWith("@/")) mod = byPath.get("src/" + spec.slice(2));
        if (!mod && spec?.startsWith(".")) {
          const target = path.resolve(path.dirname(source.fileName), spec);
          mod = byPath.get(path.relative(desktop, target).split(path.sep).join("/"));
        }
        // The list benchmark's Vite config publishes this fixture at a stable URL.
        if (spec === "/list-performance.js") mod = byPath.get("e2e/fixtures/list-performance.ts");
        if (!mod && argument.kind !== K.StringLiteral && !spec?.startsWith("data:")) {
          throw new Error(source.fileName + ": unresolved dynamic import " + node.getText());
        }
        if (mod) {
          let result = node.parent.kind === K.AwaitExpression ? node.parent : node;
          while (result.parent.kind === K.ParenthesizedExpression) result = result.parent;
          const use = result.parent;
          if (use.kind === K.VariableDeclaration) markBinding(mod, use.name);
          if (use.kind === K.PropertyAccessExpression) {
            if (result === node && use.name.text === "then") {
              const binding = use.parent.arguments?.[0]?.parameters?.[0]?.name;
              if (binding) markBinding(mod, binding);
            } else mod.used.add(use.name.text);
          }
        }
      }
      node.forEachChild(visit);
    }
    source.forEachChild(visit);
  }

  // TypeScript preserves the export symbol across an export-star edge.
  function followStars(mod, name, symbol) {
    for (const target of mod.stars) {
      if (target.used.has(name)) continue;
      if (!checker.getExportsOfModule(target.symbol).some((item) => item.id === symbol.id))
        continue;
      target.used.add(name);
      followStars(target, name, symbol);
    }
  }
  for (const mod of byPath.values()) {
    if (!mod.stars.length) continue;
    for (const symbol of checker.getExportsOfModule(mod.symbol)) {
      if (mod.used.has(symbol.name)) followStars(mod, symbol.name, symbol);
    }
  }

  let count = 0;
  const unused = [];
  for (const mod of byPath.values()) {
    if (!mod.file.startsWith("src/") || mod.file === "src/ipc/bindings.ts") continue;
    for (const exported of checker.getExportsOfModule(mod.symbol)) {
      count++;
      if (mod.used.has(exported.name)) continue;
      const decl = exported.declarations[0].resolve(project);
      const name = decl.name ?? decl;
      // A reference to the original declaration does not consume a forwarding barrel.
      const forwarded =
        decl.kind === K.ExportSpecifier ||
        decl.kind === K.NamespaceExport ||
        decl.getSourceFile().path !== mod.source.path;
      if (
        !forwarded &&
        references(checker, name).some(
          (ref) => ref.path !== mod.source.path && rootPaths.has(ref.path),
        )
      )
        continue;
      const location =
        decl.getSourceFile().path === mod.source.path
          ? ":" + (mod.source.getLineAndCharacterOfPosition(name.getStart()).line + 1)
          : "";
      unused.push(mod.file + location + " " + exported.name);
    }
  }
  for (const hit of unused.toSorted()) process.stderr.write(hit + "\n");
  process.stdout.write(
    "Checked " + count + " handwritten exports (" + unused.length + " unused).\n",
  );
  return unused.length > 0 ? 1 : 0;
}

const desktop = process.cwd();
// Tests count as consumers so exports used only by the desktop suite stay live.
const files = execFileSync(
  "git",
  ["ls-files", "--cached", "--others", "--exclude-standard", "-z", "--", "."],
  {
    cwd: desktop,
    encoding: "utf8",
  },
)
  .split("\0")
  .filter((name) => /\.[cm]?[jt]sx?$/.test(name) && existsSync(name));
if (!files.some((name) => name.startsWith("src/")))
  throw new Error("Run check:exports in the desktop package.");
// Explicit roots include .ts and .tsx siblings, including tests with the same basename.
const directory = mkdtempSync(path.join(tmpdir(), "tauminus-exports-"));
const config = path.join(directory, "tsconfig.json");
let api;
try {
  api = new API({ cwd: desktop });
  writeFileSync(
    config,
    JSON.stringify({
      extends: path.join(desktop, "tsconfig.json"),
      compilerOptions: { allowJs: true },
      files: files.map((file) => path.resolve(desktop, file)),
      include: [],
    }),
  );
  process.exitCode = scan(
    api.updateSnapshot({ openProjects: [config] }).getProject(config),
    desktop,
  );
} finally {
  api?.close();
  rmSync(config, { force: true });
  rmdirSync(directory);
}
