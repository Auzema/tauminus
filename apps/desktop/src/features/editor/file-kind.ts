// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Words the editor uses for a file it cannot show and for a save that
// failed, after the reference. Pure.

const KINDS: readonly (readonly [RegExp, string])[] = [
  [/\.(tar\.gz|tgz)$/u, "Compressed tar archive"],
  [/\.gz$/u, "Gzip archive"],
  [/\.(zip|7z|jar)$/u, "Archive"],
  [/\.tar$/u, "Tar archive"],
  [/\.(png|jpe?g|gif|webp|ico)$/u, "Image"],
  [/\.pdf$/u, "PDF document"],
  [/\.(woff2?|ttf)$/u, "Font"],
  [/\.(sqlite|db)$/u, "Database file"],
  [/\.(exe|dll|so|dylib|bin|o|a|wasm|class|pyc)$/u, "Compiled binary"],
];

/** The kind of a binary file, by its name. O(1). */
export function binaryKind(name: string): string {
  const n = name.toLowerCase();
  return KINDS.find(([re]) => re.test(n))?.[1] ?? "Binary file";
}

/** An archive draws the archive icon. */
export const isArchive = (name: string) => /\.(gz|tgz|zip|tar|7z|jar)$/iu.test(name);

/**
 * The cause of a failed save without the path the error repeats: "Permission
 * denied: /srv/app/x" reads "Permission denied". No trailing full stop.
 */
export function saveErrorCause(raw: string): string {
  const text = raw.trim().replace(/\.$/u, "");
  const m = /^(.+?):\s+(?:[A-Za-z]:\\|\/|~)/u.exec(text);
  return m ? m[1]! : text;
}
