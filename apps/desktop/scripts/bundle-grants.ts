// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { decode } from "@jridgewell/sourcemap-codec";
import { type ESTree, parseSync } from "vite";

export interface ChunkMap {
  sources: (string | null)[];
  sourcesContent?: (string | null)[];
  mappings: string;
}

function isNode(value: object): value is ESTree.Node {
  return "type" in value && typeof value.type === "string" && "start" in value && "end" in value;
}

function nodes(
  value: unknown,
  visit: (node: ESTree.Node, parent?: ESTree.Node) => void,
  parent?: ESTree.Node,
) {
  if (!value || typeof value !== "object") return;
  if (isNode(value)) {
    visit(value, parent);
    parent = value;
  }
  for (const child of Object.values(value)) nodes(child, visit, parent);
}

function ast(name: string, source: string) {
  const parsed = parseSync(name, source);
  if (parsed.errors.length) throw new Error("Cannot parse IPC source " + name);
  return parsed.program;
}

function text(node: ESTree.Node | undefined): string | undefined {
  if (node?.type === "Literal" && typeof node.value === "string") return node.value;
  return undefined;
}

/** Read Specta's method-to-wire-name mapping independently of the grants. */
function methodNames(bindings: string) {
  const methods = new Map<string, string>();
  for (const statement of ast("bindings.ts", bindings).body) {
    if (
      statement.type !== "ExportNamedDeclaration" ||
      statement.declaration?.type !== "VariableDeclaration"
    )
      continue;
    for (const decl of statement.declaration.declarations) {
      if (
        decl.id.type !== "Identifier" ||
        decl.id.name !== "commands" ||
        decl.init?.type !== "ObjectExpression"
      )
        continue;
      for (const method of decl.init.properties) {
        if (
          method.type !== "Property" ||
          method.key.type !== "Identifier" ||
          method.value.type !== "ArrowFunctionExpression"
        )
          throw new Error("Unknown Specta method");
        const calls: string[] = [];
        nodes(method.value.body, (node) => {
          if (
            node.type !== "CallExpression" ||
            node.callee.type !== "Identifier" ||
            node.callee.name !== "__TAURI_INVOKE"
          )
            return;
          const command = text(node.arguments[0]);
          if (command) calls.push(command);
        });
        const [wireName] = calls;
        if (calls.length !== 1 || !wireName)
          throw new Error("Ambiguous IPC method " + method.key.name);
        methods.set(method.key.name, wireName);
      }
    }
  }
  if (!methods.size) throw new Error("Missing generated commands");
  return methods;
}

const bindingModule = /(?:^|\/)bindings(?:\.ts)?$/u;

type Site = string | { rawWrite: string } | typeof forward;
const forward = Symbol("rawWrite passes its command to Tauri invoke");

function consumers(file: string, source: string, methods: Map<string, string>) {
  const program = ast(file, source);
  const bindings = new Set<string>();
  const localBindings: { name: string; body: ESTree.Node }[] = [];
  const understood = new Set<number>();
  const dynamicImports = new Set<number>();
  const invokes = new Set<string>();
  const rawWrites = new Set<string>();
  const isWriter = file.endsWith("/src/ipc/project-files.ts");
  let writer: { start: number; end: number; parameter: string } | undefined;
  for (const item of program.body) {
    if (
      isWriter &&
      item.type === "ExportNamedDeclaration" &&
      item.declaration?.type === "FunctionDeclaration" &&
      item.declaration.id?.name === "rawWrite"
    ) {
      const first = item.declaration.params[0];
      if (!item.declaration.body || first?.type !== "Identifier")
        throw new Error("Unknown rawWrite signature");
      writer = {
        start: item.declaration.body.start,
        end: item.declaration.body.end,
        parameter: first.name,
      };
      rawWrites.add("rawWrite");
      understood.add(item.declaration.id.start);
    }
    if (item.type !== "ImportDeclaration" || item.importKind === "type") continue;
    for (const spec of item.specifiers) {
      const from = item.source.value;
      if (spec.type !== "ImportSpecifier") {
        if (
          bindingModule.test(from) ||
          from === "@tauri-apps/api/core" ||
          from.endsWith("/project-files.ts")
        )
          throw new Error(
            "Unrecognized IPC import in " + file + ": use a named import or extend the inventory",
          );
        continue;
      }
      if (spec.importKind === "type" || spec.imported.type !== "Identifier") continue;
      const name = spec.imported.name;
      understood.add(spec.imported.start);
      understood.add(spec.local.start);
      if (bindingModule.test(from) && name === "commands") bindings.add(spec.local.name);
      if (from === "@tauri-apps/api/core" && name === "invoke") invokes.add(spec.local.name);
      if (from.endsWith("/project-files.ts") && name === "rawWrite") rawWrites.add(spec.local.name);
    }
  }
  // The online handler loads the same namespace lazily instead of pulling the bridge into startup.
  nodes(program, (node) => {
    if (node.type !== "CallExpression" || node.callee.type !== "MemberExpression") return;
    const { object, property } = node.callee;
    if (
      property.type !== "Identifier" ||
      property.name !== "then" ||
      object.type !== "ImportExpression" ||
      !bindingModule.test(text(object.source) ?? "")
    )
      return;
    const callback = node.arguments[0];
    if (callback?.type !== "ArrowFunctionExpression")
      throw new Error("Unknown dynamic IPC import in " + file);
    const param = callback.params[0];
    if (param?.type !== "ObjectPattern") throw new Error("Unknown dynamic IPC import in " + file);
    for (const member of param.properties) {
      if (
        member.type !== "Property" ||
        member.computed ||
        member.key.type !== "Identifier" ||
        member.key.name !== "commands" ||
        member.value.type !== "Identifier"
      )
        throw new Error("Unrecognized dynamic commands binding in " + file);
      understood.add(member.value.start);
      localBindings.push({ name: member.value.name, body: callback });
    }
    dynamicImports.add(object.start);
  });
  const isCommands = (node: { name: string; start: number; end: number }) =>
    bindings.has(node.name) ||
    localBindings.some(
      ({ name, body }) => name === node.name && node.start >= body.start && node.end <= body.end,
    );
  const sites = new Map<number, Site>();
  nodes(program, (node, parent) => {
    // A caller's literal identifies the raw invoke only while the adapter forwards it unchanged.
    if (
      writer &&
      node.type === "Identifier" &&
      node.name === writer.parameter &&
      node.start > writer.start &&
      node.end <= writer.end &&
      sites.get(node.start) !== forward
    ) {
      throw new Error("Unsupported rawWrite command flow in " + file);
    }
    if (
      node.type === "ImportExpression" &&
      bindingModule.test(text(node.source) ?? "") &&
      !dynamicImports.has(node.start)
    )
      throw new Error("Unrecognized dynamic IPC import in " + file);
    if (
      node.type === "MemberExpression" &&
      node.object.type === "Identifier" &&
      isCommands(node.object)
    ) {
      const property = node.property;
      const name =
        !node.computed && property.type === "Identifier" ? property.name : text(property);
      const command = name && methods.get(name);
      if (!command) throw new Error("Unknown command member in " + file);
      understood.add(node.object.start);
      sites.set(property.start, command);
    }
    if (
      node.type === "Identifier" &&
      (isCommands(node) || invokes.has(node.name) || rawWrites.has(node.name)) &&
      !understood.has(node.start)
    ) {
      const propertyKey =
        (parent?.type === "MemberExpression" && !parent.computed && parent.property === node) ||
        (parent?.type === "Property" && !parent.computed && parent.key === node);
      if (!propertyKey)
        throw new Error("Shadowed or unsupported IPC reference " + node.name + " in " + file);
    }
    if (node.type !== "CallExpression" || node.callee.type !== "Identifier") return;
    if (!invokes.has(node.callee.name) && !rawWrites.has(node.callee.name)) return;
    understood.add(node.callee.start);
    const arg = node.arguments[0];
    // rawWrite forwards this parameter unchanged. Its callers supply the wire name.
    if (
      writer &&
      node.start > writer.start &&
      node.end <= writer.end &&
      invokes.has(node.callee.name) &&
      arg?.type === "Identifier" &&
      arg.name === writer.parameter
    ) {
      sites.set(arg.start, forward);
      return;
    }
    const command = text(arg);
    if (!command || !arg) throw new Error("Unknown raw IPC command in " + file);
    sites.set(arg.start, rawWrites.has(node.callee.name) ? { rawWrite: command } : command);
  });
  return sites;
}

/** Only count original call sites with a surviving mapping in a shipped JS chunk.
 * sourcesContent also contains tree-shaken functions and generated wrappers. */
export function shippedCommands(bindings: string, maps: Iterable<ChunkMap>) {
  const methods = methodNames(bindings);
  const found = new Set<string>();
  const forwarded = new Set<string>();
  let hasForward = false;
  for (const map of maps) {
    const bySource = new Map<number, { lines: number[]; sites: Map<number, Site> }>();
    for (const [index, name] of map.sources.entries()) {
      const file = name?.replaceAll("\\", "/");
      if (!file?.includes("/src/ipc/") || file.endsWith("/bindings.ts")) continue;
      const source = map.sourcesContent?.[index];
      if (source == null) throw new Error("Missing source content for " + file);
      const sites = consumers(file, source, methods);
      if (!sites.size) continue;
      const lines = [0];
      for (const match of source.matchAll(/\n/gu)) lines.push(match.index + 1);
      bySource.set(index, { sites, lines });
    }
    if (!bySource.size) continue;
    for (const line of decode(map.mappings)) {
      for (const segment of line) {
        if (segment.length < 4) continue;
        const owner = bySource.get(segment[1]!);
        if (!owner) continue;
        const start = owner.lines[segment[2]!];
        if (start === undefined) throw new Error("Invalid original source line");
        const site = owner.sites.get(start + segment[3]!);
        if (site === forward) hasForward = true;
        else if (typeof site === "string") found.add(site);
        else if (site) forwarded.add(site.rawWrite);
      }
    }
  }
  if (forwarded.size && !hasForward)
    throw new Error("Shipped rawWrite calls have no mapped Tauri invoke");
  return new Set([...found, ...forwarded]);
}

export function compareGrants(commands: Set<string>, permissions: unknown) {
  if (
    !Array.isArray(permissions) ||
    !permissions.every((p): p is string => typeof p === "string")
  ) {
    throw new Error("Expected a list of named main permissions");
  }
  const grants = new Set(
    permissions.map((p) => {
      if (!/^allow-[a-z0-9-]+$/u.test(p)) throw new Error("Unexpected main permission " + p);
      return p.slice(6).replaceAll("-", "_");
    }),
  );
  return {
    withoutGrant: [...commands].filter((name) => !grants.has(name)).toSorted(),
    withoutBundledConsumer: [...grants].filter((name) => !commands.has(name)).toSorted(),
  };
}
