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

/** Compare address literals without resolving names or changing the selected transport. */
function hostKey(host: string): string | undefined {
  const name = host.toLowerCase();
  if (!name.includes(":")) return /^[a-z0-9.-]+$/u.test(name) ? name : undefined;
  const literal = name.startsWith("[") && name.endsWith("]") ? name.slice(1, -1) : name;
  if (!/^[a-f0-9:.]+$/u.test(literal)) return undefined;
  try {
    return new URL("http://[" + literal + "]/").hostname;
  } catch {
    return undefined;
  }
}

/** OSC 7 is a file URI from the shell. Never resolve its authority or use it to select a host. */
export function directoryReport(data: string): DirectoryReport | undefined {
  if (data.length > 4096) return undefined;
  const parts = /^file:\/\/([a-zA-Z0-9.\-[\]:]*)(\/[^?#]*)$/u.exec(data);
  if (!parts || /%2f/iu.test(data)) return undefined;
  try {
    const path = decodeURIComponent(parts[2]!);
    if (/[\p{Cc}\p{Cf}]/u.test(path) || path.split("/").includes("..") || path.startsWith("//"))
      return undefined;
    const authority = parts[1] ? hostKey(parts[1]) : "";
    return authority === undefined ? undefined : { authority, path };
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
    report.authority !== "" &&
    (report.authority === initialHost || report.authority === hostKey(scope.host ?? "localhost"))
  );
}

interface PathQuery {
  folder: string;
  prefix: string;
  base: string;
}

/** Same simple case pairs as HostPath on Windows, including its Kelvin sign exclusion. */
function windowsKey(part: string): string {
  return Array.from(part, (char) => {
    const lower = char.toLowerCase();
    return Array.from(lower).length === 1 &&
      (char.charCodeAt(0) < 128 || lower.charCodeAt(0) >= 128)
      ? lower
      : char;
  }).join("");
}

export function pathQuery(
  line: string,
  typed: TypedLine,
  cwd: string,
  root: string,
): PathQuery | undefined {
  if (
    !typed.words.some((word) => !/^[A-Za-z_][A-Za-z0-9_]*=/u.test(word)) ||
    typed.quoted ||
    !/^[\p{L}\p{N}_./:+@,%= -]+$/u.test(line) ||
    /^[=-]/u.test(typed.current) ||
    typed.current.startsWith("//") ||
    typed.current.split("/").includes("..")
  )
    return undefined;
  const windows = /^[A-Za-z]:[\\/]/u.test(root);
  if (!windows && (!root.startsWith("/") || root.startsWith("//"))) return undefined;
  const rootParts = (windows ? root.replaceAll("\\", "/") : root).split("/").filter(Boolean);
  if (windows) cwd = cwd.replace(/^\/(?=[a-z]:\/)/iu, "");
  const absolute = (value: string) => (windows ? /^[a-z]:\//iu.test(value) : value.startsWith("/"));
  if (!absolute(cwd) || (windows && cwd.includes("\\"))) return undefined;
  const slash = typed.current.lastIndexOf("/");
  const base = typed.current.slice(0, slash + 1);
  if (windows && (base.startsWith("/") || (/^[A-Za-z]:/u.test(typed.current) && !absolute(base))))
    return undefined;
  const relative = (value: string) => {
    const parts = value.split("/").filter((part) => part && part !== ".");
    if (
      parts.includes("..") ||
      !rootParts.every((part, i) => {
        const candidate = parts[i];
        return (
          candidate !== undefined &&
          (windows ? windowsKey(part) === windowsKey(candidate) : part === candidate)
        );
      })
    )
      return undefined;
    return parts.slice(rootParts.length).join("/");
  };
  if (relative(cwd) === undefined) return undefined;
  const folder = relative(absolute(base) ? base : cwd + "/" + base);
  return folder === undefined
    ? undefined
    : { folder, prefix: typed.current.slice(slash + 1), base };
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
      !/^[\p{L}\p{N}_.:+@,%=-]+$/u.test(rawName) ||
      rawName === "." ||
      rawName === ".." ||
      (!query.prefix.startsWith(".") && rawName.startsWith(".")) ||
      (!query.base && /^[=-]/u.test(rawName))
    )
      continue;
    items.push({
      name: query.base + rawName + (kind === "dir" ? "/" : ""),
      kind: kind === "dir" ? "directory" : "file",
    });
  }
  return items;
}
