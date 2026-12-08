// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readFileSync } from "node:fs";
import { type ESTree, parseSync } from "vite";
import { expect, test } from "vitest";

// Only parser nodes have source offsets. The walk also encounters arrays and scalar values.
function isNode(value: unknown): value is ESTree.Node {
  return (
    typeof value === "object" &&
    value !== null &&
    "type" in value &&
    typeof value.type === "string" &&
    "start" in value &&
    "end" in value
  );
}

function credentialFields(source: string): string[] {
  const parsed = parseSync("bindings.ts", source);
  expect(parsed.errors).toEqual([]);
  const aliases = new Map<string, ESTree.TSType>();
  const results = new Map<string, ESTree.TSType[]>();
  for (const statement of parsed.program.body) {
    if (statement.type !== "ExportNamedDeclaration") continue;
    const decl = statement.declaration;
    if (decl?.type === "TSTypeAliasDeclaration") aliases.set(decl.id.name, decl.typeAnnotation);
    if (decl?.type !== "VariableDeclaration") continue;
    for (const variable of decl.declarations) {
      if (variable.id.type !== "Identifier" || variable.id.name !== "commands") continue;
      if (variable.init?.type !== "ObjectExpression") throw new Error("Unknown commands export");
      for (const method of variable.init.properties) {
        if (
          method.type !== "Property" ||
          method.key.type !== "Identifier" ||
          method.value.type !== "ArrowFunctionExpression"
        )
          throw new Error("Unknown command declaration");
        const call = method.value.body;
        if (
          call.type !== "CallExpression" ||
          call.callee.type !== "Identifier" ||
          !["typedError", "__TAURI_INVOKE"].includes(call.callee.name) ||
          !call.typeArguments?.params.length
        ) {
          throw new Error(`Unknown return type for ${method.key.name}`);
        }
        results.set(method.key.name, call.typeArguments.params);
      }
    }
  }
  expect(results.size).toBeGreaterThan(0);

  const visited = new Set<string>();
  const findings = new Set<string>();
  function inspect(node: unknown, owner: string) {
    if (Array.isArray(node)) {
      for (const child of node) inspect(child, owner);
      return;
    }
    if (!isNode(node)) return;
    if (node.type === "TSTypeReference") {
      if (node.typeName.type !== "Identifier") throw new Error(`Unknown reference in ${owner}`);
      const name = node.typeName.name;
      const declaration = aliases.get(name);
      if (!declaration) throw new Error(`Unresolved response type ${name} in ${owner}`);
      if (!visited.has(name)) {
        visited.add(name);
        inspect(declaration, name);
      }
    }
    if (node.type === "TSPropertySignature") {
      const key = node.key;
      const name =
        key.type === "Identifier"
          ? key.name
          : key.type === "Literal"
            ? String(key.value)
            : undefined;
      if (name === undefined || node.computed) throw new Error(`Unknown property in ${owner}`);
      if (/^(?:password|passphrase|token|private[ _-]?key)$/iu.test(name))
        findings.add(`${owner}.${name}`);
    }
    for (const child of Object.values(node)) inspect(child, owner);
  }
  for (const [command, types] of results) inspect(types, command);
  return [...findings].toSorted();
}

test("IPC command responses contain no credential-named fields", () => {
  const bindings = readFileSync(new URL("./bindings.ts", import.meta.url), "utf8");
  expect(credentialFields(bindings)).toEqual([]);
});

test("follows recursive aliases, optional union variants and typed errors, excluding request fields", () => {
  const source = `
    export type Row = { name: string; next?: Row | (Row & { token?: string }) };
    export type Failure = { detail: { "private key": string } };
    export const commands = {
      read: (password: string) => typedError<Row[], Failure>(__TAURI_INVOKE("read", { password })),
      direct: () => __TAURI_INVOKE<{ passphrase?: string }>("direct")
    };
  `;
  expect(credentialFields(source)).toEqual([
    "Failure.private key",
    "Row.token",
    "direct.passphrase",
  ]);
});
