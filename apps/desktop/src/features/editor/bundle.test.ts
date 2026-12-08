// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// A session that never opens a file pays nothing for the editor (ADR 0041).
// This builds the app as it ships and reads the chunks: CodeMirror stays out
// of everything the app loads at start, comes in one chunk loaded with
// `import()` on the first open, and each language package comes in a chunk
// of its own that the editor chunk loads with `import()` on first use. The
// merge view that Compare shows loads with `import()` on the first Compare.

import { readFileSync } from "node:fs";
import { join } from "node:path";
import { gzipSync } from "node:zlib";

import { type Rolldown, build } from "vite";
import { expect, test } from "vitest";
import { compareGrants, shippedCommands } from "../../../scripts/bundle-grants.ts";

type Chunk = Rolldown.OutputChunk;

const desktop = join(import.meta.dirname, "../../..");

/** The language packages and the module of each that only its file type needs. */
const LANGUAGES: readonly [string, RegExp][] = [
  ["JavaScript and TypeScript", /@codemirror\/lang-javascript\//u],
  ["Python", /@codemirror\/lang-python\//u],
  ["Rust", /@codemirror\/lang-rust\//u],
  ["Go", /@codemirror\/lang-go\//u],
  ["JSON", /@codemirror\/lang-json\//u],
  ["YAML", /@codemirror\/lang-yaml\//u],
  ["Markdown", /@codemirror\/lang-markdown\//u],
  ["CSS", /@codemirror\/lang-css\//u],
  ["HTML", /@codemirror\/lang-html\//u],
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

// #224 still tracks a Markdown document that actually uses the script grammar.
const MARKDOWN_WITH_SCRIPT = "Markdown with embedded JavaScript";

function enforceBudget(label: string, bench: boolean): boolean {
  return bench || label !== MARKDOWN_WITH_SCRIPT;
}

test("ordinary Markdown must fit and Bench also enforces Markdown with a script", () => {
  for (const label of ["Editor", "Markdown", MARKDOWN_WITH_SCRIPT, "HTML"]) {
    expect(enforceBudget(label, true)).toBe(true);
  }
  expect(enforceBudget("Editor", false)).toBe(true);
  expect(enforceBudget("Markdown", false)).toBe(true);
  expect(enforceBudget(MARKDOWN_WITH_SCRIPT, false)).toBe(false);
  expect(enforceBudget("HTML", false)).toBe(true);
});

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

// Both the editor budget and the capability inventory use the same production build.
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

test("the main capability covers shipped command consumers and records known gaps", async () => {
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
    // #226: native project-file contracts still exercise these seven commands.
    // Runtime rename is registered, but has no shipped adapter call site yet.
    withoutBundledConsumer: [
      "fs_copy",
      "fs_create",
      "fs_read",
      "fs_read_range",
      "fs_rename",
      "fs_stat",
      "fs_write",
      "runtime_rename",
    ],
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
    const required = enforceBudget(label, process.env["TAUMINUS_BENCH_BUNDLE"] === "1");
    expect.soft(passed || !required, `${label}: ${bytes} gzip bytes, budget < ${limit}`).toBe(true);
  }

  const store = owner(/\/src\/features\/editor\/editor-store\.ts$/u);
  const editor = importedRoot(new Set([store]), EDITOR_CHUNK);
  const withEditor = staticClosure([editor], byFile);
  expect(withEditor.has(owner(EDITOR_CHUNK))).toBe(true);
  checkBudget("Editor", withEditor, startup, 110_000);
  expect(
    [...withEditor].some((c) => c.moduleIds.some((id) => id.includes("@codemirror/view/"))),
  ).toBe(true);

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
    const scriptModule = /@codemirror\/lang-javascript\//u;
    expect(closure.has(owner(scriptModule)), `${name} before a script`).toBe(false);
    const script = importedRoot(closure, scriptModule);
    checkBudget(
      name === "Markdown" ? MARKDOWN_WITH_SCRIPT : "HTML with embedded JavaScript",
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
