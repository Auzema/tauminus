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

function* nodes(value: unknown): Generator<ESTree.Node> {
  if (Array.isArray(value)) {
    for (const child of value) yield* nodes(child);
  } else if (isNode(value)) {
    yield value;
    for (const child of Object.values(value)) yield* nodes(child);
  }
}

function credentialFields(source: string, { requireChannels = true } = {}): string[] {
  const parsed = parseSync("bindings.ts", source);
  expect(parsed.errors).toEqual([]);
  const channelNames = new Set<string>();
  for (const statement of parsed.program.body) {
    if (statement.type !== "ImportDeclaration" || statement.source.value !== "@tauri-apps/api/core")
      continue;
    for (const specifier of statement.specifiers) {
      if (
        specifier.type === "ImportSpecifier" &&
        specifier.imported.type === "Identifier" &&
        specifier.imported.name === "Channel"
      )
        channelNames.add(specifier.local.name);
    }
  }
  const aliases = new Map<string, ESTree.TSType>();
  const results = new Map<string, ESTree.TSType[]>();
  let sawChannelPayload = false;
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
        const responses = [...call.typeArguments.params];
        for (const node of nodes(method.value.params)) {
          if (
            node.type !== "TSTypeReference" ||
            node.typeName.type !== "Identifier" ||
            !channelNames.has(node.typeName.name)
          )
            continue;
          if (node.typeArguments?.params.length !== 1)
            throw new Error(`Unknown channel payload in ${method.key.name}`);
          responses.push(...node.typeArguments.params);
          sawChannelPayload = true;
        }
        results.set(method.key.name, responses);
      }
    }
  }
  expect(results.size).toBeGreaterThan(0);
  if (requireChannels && !sawChannelPayload)
    throw new Error("Found no Tauri channel payloads in generated command parameters");

  const visited = new Set<string>();
  const findings = new Set<string>();
  function inspect(root: unknown, owner: string) {
    for (const node of nodes(root)) {
      if (node.type === "TSTypeReference") {
        if (node.typeName.type !== "Identifier") throw new Error(`Unknown reference in ${owner}`);
        const name = node.typeName.name;
        const declaration = aliases.get(name);
        // Tauri delivers binary channel data as raw bytes.
        if (!declaration && name === "ArrayBuffer" && !node.typeArguments) continue;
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
    }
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
  expect(credentialFields(source, { requireChannels: false })).toEqual([
    "Failure.private key",
    "Row.token",
    "direct.passphrase",
  ]);
});

test("scans channel payloads and leaves ordinary request fields out of responses", () => {
  const source = `
    import { Channel as EventChannel } from "@tauri-apps/api/core";
    export type Event = { child: Event } | { token?: string };
    export type Request = { password: string };
    export const commands = {
      open: (request: Request, bytes: EventChannel<ArrayBuffer>, onEvent: EventChannel<Event> | null,
             onExit: EventChannel<{ passphrase: string }>) => __TAURI_INVOKE<void>("open")
    };
  `;
  expect(credentialFields(source)).toEqual(["Event.token", "open.passphrase"]);
});

test("rejects a channel whose payload type cannot be resolved", () => {
  const source = `
    import { Channel } from "@tauri-apps/api/core";
    export const commands = {
      watch: (onEvent: Channel<UnknownEvent>) => __TAURI_INVOKE<void>("watch")
    };
  `;
  expect(() => credentialFields(source)).toThrow("Unresolved response type UnknownEvent in watch");
});

test.each([
  ["namespace import", 'import * as core from "@tauri-apps/api/core";', "core.Channel<string>"],
  ["missing import", "", "Channel<string>"],
  ["unused import", 'import { Channel } from "@tauri-apps/api/core";', "string"],
])("rejects missing channel coverage with a %s", (_name, declaration, parameterType) => {
  const source = `
    ${declaration}
    export const commands = {
      watch: (event: ${parameterType}) => __TAURI_INVOKE<void>("watch")
    };
  `;
  expect(() => credentialFields(source)).toThrow(
    "Found no Tauri channel payloads in generated command parameters",
  );
});
