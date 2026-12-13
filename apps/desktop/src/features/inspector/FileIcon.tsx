// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { File, FileCode, FileLock, FileText, FileZip } from "@/design/icons.tsx";

/** Which file a name is, for its icon and colour, as the reference sorts them. */
function fileKind(name: string): {
  kind: "code" | "text" | "cfg" | "archive" | "key" | "plain";
  tone?: string;
} {
  const lower = name.toLowerCase();
  const dot = lower.lastIndexOf(".");
  const ext = dot > 0 ? lower.slice(dot + 1) : "";
  if ((lower.startsWith("id_") || ext === "pem" || ext === "key") && ext !== "pub")
    return { kind: "key", tone: "key" };
  const lang: Record<string, string> = {
    ts: "ts",
    tsx: "ts",
    js: "js",
    jsx: "js",
    mjs: "js",
    cjs: "js",
    rs: "rs",
    py: "py",
    sh: "sh",
  };
  if (lang[ext]) return { kind: "code", tone: lang[ext] };
  if (["go", "c", "h", "cpp", "java", "rb", "php", "css", "html"].includes(ext))
    return { kind: "code" };
  if (ext === "json") return { kind: "code", tone: "json" };
  if (["md", "txt", "log", "pdf"].includes(ext))
    return { kind: "text", ...(ext === "md" ? { tone: "md" } : {}) };
  if (
    ["yaml", "yml", "toml", "conf", "env", "ini", "lock", "gitconfig", "gitignore"].includes(ext) ||
    ["config", "makefile", "known_hosts", ".gitignore", ".env"].includes(lower)
  )
    return { kind: "cfg", tone: "cfg" };
  if (["gz", "tar", "zip", "tgz", "7z", "exe"].includes(ext)) return { kind: "archive" };
  return { kind: "plain" };
}

const ICONS = {
  code: FileCode,
  text: FileText,
  cfg: File,
  archive: FileZip,
  key: FileLock,
  plain: File,
};

/** A file's icon in the Files tree, tinted by its type as in the reference. */
export function FileIcon({ name }: { name: string }) {
  const { kind, tone } = fileKind(name);
  const Icon = ICONS[kind];
  return <Icon aria-hidden data-tone={tone} className="inspector-file-icon" />;
}
