// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// A terminal's title, as a program sets it, made fit for a tab's name.

/** A Windows console's default title: the full path of the program it runs. */
const PROGRAM_PATH = /^(?:[a-z]:)?[\\/](?:[^\\/]+[\\/])*([^\\/]+)\.(?:exe|com|bat|cmd)$/iu;

/**
 * Keeps a title short and printable. A Windows console names itself after
 * its program's full path (`C:\WINDOWS\system32\cmd.exe`): that becomes the
 * program's name (`cmd`), as a tab names its shell.
 */
export function sanitizeTitle(title: string): string {
  let clean = "";
  for (const char of title) {
    const code = char.codePointAt(0) ?? 0;
    if (code >= 0x20 && !(code >= 0x7f && code <= 0x9f)) clean += char;
  }
  clean = clean.trim();
  return (PROGRAM_PATH.exec(clean)?.[1] ?? clean).slice(0, 120);
}
