// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Suggestion } from "./match.ts";
import type { TypedLine } from "./tokenize.ts";

export interface PathScope {
  project: string;
  root: string;
  /** The SSH destination, or null on This computer. */
  host: string | null;
}

export interface PathSource {
  current(): PathScope | undefined;
  list(project: string, folder: string): Promise<{ entries: readonly PathEntry[] }>;
}

interface PathEntry {
  rawName: string;
  kind: string;
}

export interface DirectoryReport {
  authority: string;
  path: string;
}

/** OSC 7 is a file URI from the shell. Never resolve its authority or use it to select a host. */
export function directoryReport(data: string): DirectoryReport | undefined {
  if (data.length > 4096) return undefined;
  const parts = /^file:\/\/([a-zA-Z0-9.\-[\]:]*)(\/[^?#]*)$/u.exec(data);
  if (!parts || /%(?:2f|5c)/iu.test(data)) return undefined;
  try {
    const path = decodeURIComponent(parts[2]!);
    if (/[\p{Cc}\p{Cf}\\]/u.test(path) || path.split("/").includes("..") || path.startsWith("//"))
      return undefined;
    return { authority: parts[1]!.toLowerCase(), path: path.replace(/^\/(?=[A-Za-z]:\/)/u, "") };
  } catch {
    return undefined;
  }
}

export function matchesAuthority(
  report: DirectoryReport,
  scope: PathScope,
  initialHost: string | undefined,
): boolean {
  return (
    report.authority === "" ||
    report.authority === initialHost ||
    report.authority === (scope.host?.toLowerCase() ?? "localhost")
  );
}

interface PathQuery {
  folder: string;
  prefix: string;
  base: string;
}

function absolute(path: string): boolean {
  return /^(?:\/(?!\/)|[A-Za-z]:\/)/u.test(path);
}

/** Map exactly one literal argument directory to the pane project's relative namespace. */
export function pathQuery(
  line: string,
  typed: TypedLine,
  cwd: string,
  root: string,
): PathQuery | undefined {
  if (
    !typed.words.length ||
    typed.quoted ||
    !/^[\p{L}\p{N}_./: -]+$/u.test(line) ||
    typed.current.startsWith("-") ||
    !absolute(cwd)
  )
    return undefined;
  const normalizedRoot = root.replaceAll("\\", "/").replace(/\/+$/u, "");
  if (!absolute(root.replaceAll("\\", "/")) || root.startsWith("\\\\")) return undefined;
  const slash = typed.current.lastIndexOf("/");
  const base = typed.current.slice(0, slash + 1);
  if (typed.current.startsWith("//") || typed.current.split("/").includes("..")) return undefined;
  const joined = (absolute(base) ? base : cwd + "/" + base)
    .replace(/\/(?:\.\/|\/)+/gu, "/")
    .replace(/\/+$/u, "");
  const inScope = (p: string) => p === normalizedRoot || p.startsWith(normalizedRoot + "/");
  if (!inScope(cwd.replace(/\/+$/u, "")) || !inScope(joined)) return undefined;
  return {
    folder: joined.slice(normalizedRoot.length).replace(/^\//u, ""),
    prefix: typed.current.slice(slash + 1),
    base,
  };
}

export function pathSuggestions(
  query: PathQuery,
  entries: readonly PathEntry[],
  limit: number,
): Suggestion[] {
  const items: Suggestion[] = [];
  for (const { rawName, kind } of entries) {
    if (items.length >= limit) break;
    // A shell could expand, split or execute other bytes. Preserve the existing
    // no-quoting rule and never substitute a sanitized display name for the raw name.
    if (
      (kind !== "file" && kind !== "dir") ||
      !rawName.startsWith(query.prefix) ||
      !/^[\p{L}\p{N}_.-]+$/u.test(rawName) ||
      rawName === "." ||
      rawName === ".." ||
      (!query.prefix.startsWith(".") && rawName.startsWith(".")) ||
      (!query.base && rawName.startsWith("-"))
    )
      continue;
    items.push({
      name: query.base + rawName + (kind === "dir" ? "/" : ""),
      kind: kind === "dir" ? "directory" : "file",
    });
  }
  return items;
}
