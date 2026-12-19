// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// A session that never opens a file pays nothing for the editor (ADR 0041).
// This builds the app as it ships and reads the chunks: CodeMirror stays out
// of everything the app loads at start, comes in one chunk loaded with
// `import()` on the first open, and each language package comes in a chunk
// of its own that the editor chunk loads with `import()` on first use. The
// merge view that Compare shows loads with `import()` on the first Compare.

import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join } from "node:path";
import { gzipSync } from "node:zlib";

import type { LRLanguage } from "@codemirror/language";
import { type Rolldown, build, normalizePath } from "vite";
import { expect, test } from "vitest";
import { grammarTables } from "../../../scripts/grammar-tables.ts";
import { compareGrants, shippedCommands } from "../../../scripts/bundle-grants.ts";

type Chunk = Rolldown.OutputChunk;

const desktop = join(import.meta.dirname, "../../..");

/** The language packages and the module of each that only its file type needs. */
const LANGUAGES: readonly [string, RegExp][] = [
  ["JavaScript and TypeScript", /@codemirror\/lang-javascript\/dist\/grammar\.js$/u],
  ["Python", /@codemirror\/lang-python\//u],
  ["Rust", /@codemirror\/lang-rust\//u],
  ["Go", /@codemirror\/lang-go\//u],
  ["JSON", /@codemirror\/lang-json\//u],
  ["YAML", /@codemirror\/lang-yaml\//u],
  ["Markdown", /@codemirror\/lang-markdown\/dist\/index\.js$/u],
  ["CSS", /@codemirror\/lang-css\/dist\/index\.js$/u],
  ["HTML", /@codemirror\/lang-html\/dist\/index\.js$/u],
  ["SQL", /@codemirror\/lang-sql\//u],
  ["Shell", /@codemirror\/legacy-modes\/mode\/shell\./u],
  ["TOML", /@codemirror\/legacy-modes\/mode\/toml\./u],
];

const CODEMIRROR = /\/(?:@codemirror|@lezer)\//u;
const EDITOR_CHUNK = /\/src\/features\/editor\/codemirror\.ts$/u;

/** The chunks `roots` load before they run: themselves and their static imports. O(chunks). */
function staticClosure(roots: readonly Chunk[], byFile: ReadonlyMap<string, Chunk>): Set<Chunk> {
  const seen = new Set<Chunk>();
  const queue = [...roots];
  for (let chunk = queue.pop(); chunk; chunk = queue.pop()) {
    if (seen.has(chunk)) continue;
    seen.add(chunk);
    for (const file of chunk.imports) {
      const next = byFile.get(file);
      if (next) queue.push(next);
    }
  }
  return seen;
}

/** Each emitted file is compressed separately and fetched at most once. */
function uncachedBytes(
  closure: ReadonlySet<Pick<Chunk, "code">>,
  cached: ReadonlySet<Pick<Chunk, "code">>,
) {
  let bytes = 0;
  for (const chunk of closure) {
    if (!cached.has(chunk)) bytes += gzipSync(chunk.code, { level: 9 }).byteLength;
  }
  return bytes;
}

test("a cold open can exceed the budget even when both assets fit individually", () => {
  const facade = { code: "export { editor } from './editor.js';" };
  const shared = { code: "export const editor = 'document';" };
  const limit = 75;
  const empty = new Set<Chunk>();
  for (const asset of [facade, shared]) {
    expect(uncachedBytes(new Set([asset]), empty)).toBeLessThan(limit);
  }
  const closure = new Set([facade, shared]);
  expect(uncachedBytes(closure, empty)).toBeGreaterThan(limit);
  expect(uncachedBytes(closure, new Set([shared]))).toBe(uncachedBytes(new Set([facade]), empty));
});

test("other production consumers retain the public language completion exports", async () => {
  // A real package-local importer lets Vite resolve the unmodified dependency.
  const entry = normalizePath(join(desktop, "completion-export-check.ts"));
  const exportsByLanguage = {
    javascript: [
      "completionPath",
      "localCompletionSource",
      "scopeCompletionSource",
      "snippets",
      "typescriptSnippets",
    ],
    css: ["cssCompletionSource", "defineCSSCompletionSource"],
    html: ["htmlCompletionSource", "htmlCompletionSourceWith"],
  };
  const result = await build({
    configFile: false,
    root: desktop,
    logLevel: "silent",
    plugins: [
      grammarTables(),
      {
        name: "completion-export-check",
        enforce: "pre",
        resolveId(id) {
          return normalizePath(id) === entry ? entry : null;
        },
        load(id) {
          return id === entry
            ? Object.entries(exportsByLanguage)
                .map(
                  ([language, names]) =>
                    `export {${names.join(",")}} from '@codemirror/lang-${language}';`,
                )
                .join("\n")
            : null;
        },
      },
    ],
    build: { write: false, lib: { entry, formats: ["es"] } },
  });
  const outputs = Array.isArray(result) ? result : [result];
  const exported = outputs.flatMap((output) =>
    "output" in output
      ? output.output.flatMap((item) => (item.type === "chunk" && item.isEntry ? item.exports : []))
      : [],
  );
  expect(exported.toSorted()).toEqual(Object.values(exportsByLanguage).flat().toSorted());
});

type Grammar = { parser: Pick<LRLanguage["parser"], "parse" | "configure"> };

function assertGrammar(module: unknown): asserts module is Grammar {
  if (
    typeof module !== "object" ||
    module === null ||
    !("parser" in module) ||
    typeof module.parser !== "object" ||
    module.parser === null ||
    !("parse" in module.parser) ||
    typeof module.parser.parse !== "function" ||
    !("configure" in module.parser) ||
    typeof module.parser.configure !== "function"
  )
    throw new Error("Expected a Lezer module exporting a parser");
}

// Enter/leave order retains the hierarchy. Ranges distinguish trees whose node
// names agree but whose tokens cover different text in the editor.
function syntaxNodes(grammar: Grammar, source: string, dialect: string) {
  const nodes: (string | [string, number, number])[] = [];
  let hasError = false;
  const parser = dialect ? grammar.parser.configure({ dialect }) : grammar.parser;
  parser.parse(source).iterate({
    enter(node) {
      hasError ||= node.type.isError;
      nodes.push([node.name, node.from, node.to]);
    },
    leave() {
      nodes.push("/");
    },
  });
  return { nodes, hasError };
}

test.each([
  [
    "javascript",
    "const pattern = /[a-z]+/giu;\nconst chosen = items?.[0] ?? 'none';",
    "function unfinished(a {",
  ],
  [
    "css",
    "@media (min-width: 40em) { .note:hover { color: var(--accent); } }",
    ".note { color: rgb(",
  ],
  [
    "html",
    '<section title="A&amp;B"><!-- note --><strong>café</strong></section>',
    '<span title="open',
  ],
])(
  "the production %s parser matches the original Lezer syntax tree",
  async (language, valid, incomplete) => {
    // Resolve the same installed version that the editor language uses. Load
    // upstream's parser directly so its own decoder provides the reference.
    const require = createRequire(import.meta.url);
    const languageRequire = createRequire(require.resolve(`@codemirror/lang-${language}`));
    const grammar = `@lezer/${language}`;
    const original: unknown = languageRequire(grammar);
    assertGrammar(original);
    const entry = join(dirname(languageRequire.resolve(grammar)), "index.js");
    const built = await build({
      configFile: false,
      root: desktop,
      plugins: [grammarTables()],
      logLevel: "silent",
      build: { write: false, lib: { entry, formats: ["es"] } },
    });
    const outputs = Array.isArray(built) ? built : [built];
    const entries = outputs.flatMap((output) =>
      "output" in output
        ? output.output.filter((item): item is Chunk => item.type === "chunk" && item.isEntry)
        : [],
    );
    expect(entries).toHaveLength(1);
    const chunk = entries[0]!;
    expect(
      chunk.moduleIds.some((id) => id.endsWith("/src/features/editor/grammar-tables.ts")),
    ).toBe(true);
    const url = "data:text/javascript;base64," + Buffer.from(chunk.code).toString("base64");
    const production: unknown = await import(/* @vite-ignore */ url);
    assertGrammar(production);
    const fixtures: [string, string][] = [
      ["", valid],
      ["", incomplete],
    ];
    if (language === "javascript") {
      // @codemirror/lang-javascript selects these dialects for .ts, .jsx and .tsx.
      fixtures.push(
        ["ts", "type Pair<T> = { first: T }; const box: Pair<number> = { first: 1 };"],
        ["jsx", 'const view = <Panel mode="wide">{items.map(render)}</Panel>;'],
        ["jsx ts", "type Props<T> = { value: T }; const view = <Box value={1} />;"],
      );
    }
    for (const [dialect, source] of fixtures) {
      const reference = syntaxNodes(original, source, dialect);
      expect(reference.hasError).toBe(source === incomplete);
      expect(syntaxNodes(production, source, dialect)).toEqual(reference);
    }
  },
);

// Share one production build across the budget, capability and design checks.
async function buildChunks(): Promise<Chunk[]> {
  const result = await build({
    root: desktop,
    configFile: join(desktop, "vite.config.ts"),
    logLevel: "silent",
    build: { write: false },
  });
  const outputs = Array.isArray(result) ? result : [result];
  return outputs
    .flatMap((output) => ("output" in output ? output.output : []))
    .filter((item): item is Chunk => item.type === "chunk");
}

let bundle: Promise<Chunk[]> | undefined;
function productionChunks() {
  return (bundle ??= buildChunks());
}

function developmentOnly(id: string) {
  const path = normalizePath(id).replace(normalizePath(desktop) + "/", "/");
  if (path.includes("/node_modules/")) return false;
  // The isolated browser view is a production feature.
  if (
    path === "/src/features/preview/WebPreview.tsx" ||
    path === "/src/features/preview/preview-controller.ts" ||
    path === "/src/ipc/preview.ts"
  )
    return false;
  return /\/(?:e2e|__tests__|fixtures?|gallery|design-gallery|design-preview|preview|preview-ui|test-support|select-testing|fake-[^/]+|[^/]+\.(?:test|spec))(?:[./?]|$)/u.test(
    path,
  );
}

test("distinguishes design experiments and fixtures from product previews", () => {
  for (const path of [
    "src/design/gallery.tsx",
    "src/design/preview.css",
    "src/preview/index.ts",
    "src/ipc/fake-hosts.ts",
    "src/app/Root.test.tsx",
    "e2e/fixtures/list.ts",
  ])
    expect(developmentOnly(join(desktop, path))).toBe(true);
  for (const path of [
    "src/features/preview/WebPreview.tsx",
    "src/ipc/preview.ts",
    "src/design/Dialog.tsx",
  ])
    expect(developmentOnly(join(desktop, path))).toBe(false);
});

test("production chunks exclude galleries, UI previews and test adapters", async () => {
  const modules = (await productionChunks()).flatMap((chunk) => chunk.moduleIds);
  expect(modules.some((id) => normalizePath(id).endsWith("/src/main.tsx"))).toBe(true);
  expect(modules.filter(developmentOnly)).toEqual([]);
}, 600_000);

test("the main capability grants exactly the commands used by the shipped desktop", async () => {
  const chunks = await productionChunks();
  const maps = chunks.flatMap((chunk) => (chunk.map ? [chunk.map] : []));
  const bindings = readFileSync(join(desktop, "src/ipc/bindings.ts"), "utf8");
  const capability: unknown = JSON.parse(
    readFileSync(join(desktop, "src-tauri/capabilities/main.json"), "utf8"),
  );
  if (!capability || typeof capability !== "object" || !("permissions" in capability))
    throw new Error("Missing main capability permissions");
  const commands = shippedCommands(bindings, maps);
  expect(compareGrants(commands, capability.permissions)).toEqual({
    withoutGrant: [],
    withoutBundledConsumer: [],
  });
}, 600_000);

test("the editor chunk and each language chunk load only on first use", async () => {
  const chunks = await productionChunks();
  const byFile = new Map(chunks.map((chunk) => [chunk.fileName, chunk]));
  const owner = (module: RegExp): Chunk => {
    const found = chunks.filter((chunk) => chunk.moduleIds.some((id) => module.test(id)));
    expect(
      found.map((chunk) => chunk.fileName),
      `chunks holding ${module.source}`,
    ).toHaveLength(1);
    return found[0]!;
  };

  const entries = chunks.filter((chunk) => chunk.isEntry);
  expect(entries.length).toBeGreaterThan(0);
  const startup = staticClosure(entries, byFile);
  const atStart = [...startup].flatMap((chunk) =>
    chunk.moduleIds.filter((id) => CODEMIRROR.test(id) || EDITOR_CHUNK.test(id)),
  );
  expect(atStart).toEqual([]);

  // Follow the actual import target, including a generated facade when its
  // implementation was extracted into a shared chunk.
  function importedRoot(from: Set<Chunk>, module: RegExp) {
    const targets = new Set([...from].flatMap((chunk) => chunk.dynamicImports));
    const found = chunks.filter(
      (chunk) => targets.has(chunk.fileName) && module.test(chunk.facadeModuleId ?? ""),
    );
    expect(found).toHaveLength(1);
    return found[0]!;
  }

  function checkBudget(label: string, closure: Set<Chunk>, cached: Set<Chunk>, limit: number) {
    const bytes = uncachedBytes(closure, cached);
    const passed = bytes < limit;
    const status = passed ? "passed" : "missed";
    process.stdout.write(`${label}: ${bytes} uncached gzip bytes, budget < ${limit} (${status})\n`);
    expect.soft(passed, `${label}: ${bytes} gzip bytes, budget < ${limit}`).toBe(true);
  }

  const store = owner(/\/src\/features\/editor\/editor-store\.ts$/u);
  const editor = importedRoot(new Set([store]), EDITOR_CHUNK);
  const withEditor = staticClosure([editor], byFile);
  expect(withEditor.has(owner(EDITOR_CHUNK))).toBe(true);
  checkBudget("Editor", withEditor, startup, 110_000);
  expect(
    [...withEditor].some((c) => c.moduleIds.some((id) => id.includes("@codemirror/view/"))),
  ).toBe(true);
  // Every editor surface loads the theme and the core it imports, so they
  // ship as one chunk (vite.config.ts) rather than split by lazy importers.
  const core = owner(/\/src\/features\/editor\/theme\.ts$/u);
  expect(withEditor.has(core)).toBe(true);
  for (const module of [
    /@codemirror\/state\//u,
    /@codemirror\/view\//u,
    /@codemirror\/language\//u,
  ]) {
    expect(owner(module).fileName, `chunk holding ${module.source}`).toBe(core.fileName);
  }

  const languageChunks = new Set<Chunk>();
  const cached = new Set([...startup, ...withEditor]);
  const markdownPreview = importedRoot(
    new Set([store]),
    /features\/editor\/markdown-preview\.ts$/u,
  );
  for (const [name, module] of LANGUAGES) {
    const language = owner(module);
    languageChunks.add(language);
    expect(cached.has(language), `${name} before first use`).toBe(false);
    const target = importedRoot(withEditor, module);
    // EditorPane displays the preview automatically on a normal Markdown open.
    const closure = staticClosure(
      name === "Markdown" ? [target, markdownPreview] : [target],
      byFile,
    );
    expect(closure.has(language), `${name} loaded by the editor`).toBe(true);
    checkBudget(name, closure, cached, 75_000);
    if (name !== "Markdown" && name !== "HTML") continue;
    const scriptModule = /@codemirror\/lang-javascript\/dist\/grammar\.js$/u;
    expect(closure.has(owner(scriptModule)), `${name} before a script`).toBe(false);
    const script = importedRoot(closure, scriptModule);
    checkBudget(
      name === "Markdown" ? "Markdown with embedded JavaScript" : "HTML with embedded JavaScript",
      staticClosure([...closure, script], byFile),
      cached,
      75_000,
    );
  }
  expect(languageChunks.size, "one chunk per language").toBe(LANGUAGES.length);

  // The merge view comes with Compare, after a conflict, and with nothing else.
  const compare = owner(/features\/editor\/compare\.ts$/u);
  const merge = owner(/@codemirror\/merge\//u);
  for (const chunk of [compare, merge]) {
    expect(startup.has(chunk), `${chunk.fileName} at start`).toBe(false);
    expect(withEditor.has(chunk), `${chunk.fileName} with the editor chunk`).toBe(false);
  }
  expect(chunks.some((chunk) => chunk.dynamicImports.includes(compare.fileName))).toBe(true);
  expect(staticClosure([compare], byFile).has(merge)).toBe(true);
}, 600_000);
