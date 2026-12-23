// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** Git relative paths already use slash. Only Windows roots need conversion. */
export function gitRoot(path: string): string {
  const windows = /^(?:[a-z]:[\\/]|\\\\)/iu.test(path);
  return (windows ? path.replaceAll("\\", "/") : path).replace(/\/$/u, "");
}

/**
 * Text as NTFS compares names, the rule `HostPath` folds Windows paths by:
 * ASCII and simple case pairs, never a non-ASCII character into ASCII (the
 * Kelvin sign stays apart from `k`).
 */
function fold(text: string): string {
  let out = "";
  for (const c of text) {
    const lower = c.toLowerCase();
    const single = String.fromCodePoint(lower.codePointAt(0) ?? 0) === lower;
    out += single && (c.charCodeAt(0) < 0x80 || lower.charCodeAt(0) >= 0x80) ? lower : c;
  }
  return out;
}

/**
 * `path` below `root`, both Git roots: "" for the root itself, the rest
 * without its leading slash, or undefined when `path` is not inside. A
 * Windows root ignores letter case as its host does: Git spells the
 * repository root as on disk, the project keeps the case it was added in.
 */
export function belowRoot(path: string, root: string): string | undefined {
  const head = path.slice(0, root.length);
  const windows = /^(?:[a-z]:(?:\/|$)|\/\/)/iu.test(root);
  if (windows ? fold(head) !== fold(root) : head !== root) return undefined;
  if (path.length === root.length) return "";
  return path[root.length] === "/" ? path.slice(root.length + 1) : undefined;
}

/**
 * `path` below the first of `roots` it is inside, as `belowRoot` gives it,
 * all three as hosts spell them; undefined when it is inside none.
 */
export function belowRoots(path: string, roots: readonly string[]): string | undefined {
  for (const root of roots) {
    const below = belowRoot(gitRoot(path), gitRoot(root));
    if (below !== undefined) return below;
  }
  return undefined;
}
