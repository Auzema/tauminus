// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What the status bar names and what the editor highlights, decided from the
// file name alone. No CodeMirror here: the store reads this before the editor
// chunk has loaded.

/** The languages ADR 0041 highlights; every other file is plain text. */
export type LanguageId =
  | "typescript"
  | "tsx"
  | "javascript"
  | "jsx"
  | "python"
  | "rust"
  | "go"
  | "shell"
  | "json"
  | "yaml"
  | "toml"
  | "markdown"
  | "css"
  | "html"
  | "sql"
  | "plain";

export interface Language {
  readonly id: LanguageId;
  /** The status bar's name for it. */
  readonly label: string;
}

/** No grammar: a file of no known type, or one whose package did not load. */
export const PLAIN: Language = { id: "plain", label: "Plain text" };

const LABELS: Readonly<Record<LanguageId, string>> = {
  typescript: "TypeScript",
  tsx: "TypeScript JSX",
  javascript: "JavaScript",
  jsx: "JavaScript JSX",
  python: "Python",
  rust: "Rust",
  go: "Go",
  shell: "Shell",
  json: "JSON",
  yaml: "YAML",
  toml: "TOML",
  markdown: "Markdown",
  css: "CSS",
  html: "HTML",
  sql: "SQL",
  plain: "Plain text",
};

// Maps, not object literals: a file named `x.constructor` must not find a
// property of Object.prototype.
const BY_EXTENSION = new Map<string, LanguageId>([
  ["ts", "typescript"],
  ["mts", "typescript"],
  ["cts", "typescript"],
  ["tsx", "tsx"],
  ["js", "javascript"],
  ["mjs", "javascript"],
  ["cjs", "javascript"],
  ["jsx", "jsx"],
  ["py", "python"],
  ["pyi", "python"],
  ["rs", "rust"],
  ["go", "go"],
  ["sh", "shell"],
  ["bash", "shell"],
  ["zsh", "shell"],
  ["json", "json"],
  ["yaml", "yaml"],
  ["yml", "yaml"],
  ["toml", "toml"],
  ["md", "markdown"],
  ["markdown", "markdown"],
  ["css", "css"],
  ["html", "html"],
  ["htm", "html"],
  ["sql", "sql"],
]);

/** Whole names that say their language without an extension. */
const BY_NAME = new Map<string, LanguageId>([
  [".bashrc", "shell"],
  [".bash_profile", "shell"],
  [".profile", "shell"],
  [".zshrc", "shell"],
  [".zprofile", "shell"],
]);

/** The language of a project path, by its name and then its extension. O(length of the path). */
export function languageOf(path: string): Language {
  const name = path.slice(path.lastIndexOf("/") + 1);
  const dot = name.lastIndexOf(".");
  const id =
    BY_NAME.get(name) ??
    (dot > 0 ? BY_EXTENSION.get(name.slice(dot + 1).toLowerCase()) : undefined) ??
    "plain";
  return { id, label: LABELS[id] };
}

export interface Indent {
  /** Tabs indent; else spaces. */
  readonly tabs: boolean;
  /** Columns per level: the space count, or the tab width. */
  readonly width: number;
}

/** What a file with no indented lines starts with. */
function fallback(language: LanguageId): Indent {
  if (language === "go") return { tabs: true, width: 4 };
  if (language === "python" || language === "rust") return { tabs: false, width: 4 };
  return { tabs: false, width: 2 };
}

/** Lines read to decide; enough for any file's habit, and bounded for a large one. */
const SAMPLE_LINES = 2000;

/**
 * The indent a file already uses. Tabs when more lines start with a tab than
 * with spaces. Otherwise the most common step between the indents of
 * consecutive lines, on a tie the smaller step. A line that starts with `*`
 * under one that starts with `/*` or `*` counts for nothing: the space before
 * that `*` is a block comment's margin, not an indent (Markdown's `*` starts
 * a list item, which counts). A file with no indented line takes its
 * language's usual indent. O(text read), at most 2000 lines.
 */
export function detectIndent(text: string, language: LanguageId): Indent {
  let tabbed = 0;
  let spaced = 0;
  let previous = 0;
  let above = "";
  const steps = new Map<number, number>();
  let start = 0;
  for (let n = 0; n < SAMPLE_LINES && start <= text.length; n++) {
    const end = text.indexOf("\n", start);
    const line = text.slice(start, end < 0 ? text.length : end);
    start = end < 0 ? text.length + 1 : end + 1;
    const body = line.trimStart();
    if (body === "") continue;
    const margin =
      language !== "markdown" &&
      body.startsWith("*") &&
      (above.startsWith("/*") || above.startsWith("*"));
    above = body;
    if (margin) continue;
    if (line.startsWith("\t")) {
      tabbed++;
      continue;
    }
    const columns = line.length - body.length;
    if (columns > 0) spaced++;
    const step = Math.abs(columns - previous);
    if (step > 0) steps.set(step, (steps.get(step) ?? 0) + 1);
    previous = columns;
  }
  if (tabbed > spaced) return { tabs: true, width: 4 };
  let best: [number, number] | undefined;
  for (const [step, count] of steps) {
    if (!best || count > best[1] || (count === best[1] && step < best[0])) best = [step, count];
  }
  return best ? { tabs: false, width: best[0] } : fallback(language);
}

/** An explicit width uses spaces. Detect from file restores the file's original indent. */
export function effectiveIndent(detected: Indent, width: number | undefined): Indent {
  return width === undefined ? detected : { tabs: false, width };
}

/** "Spaces: 2" or "Tabs", as the status bar shows it. */
export function indentLabel(indent: Indent): string {
  return indent.tabs ? "Tabs" : `Spaces: ${indent.width}`;
}
