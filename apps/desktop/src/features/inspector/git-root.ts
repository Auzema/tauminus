// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** Git relative paths already use slash. Only Windows roots need conversion. */
export function gitRoot(path: string): string {
  const windows = /^(?:[a-z]:[\\/]|\\\\)/iu.test(path);
  return (windows ? path.replaceAll("\\", "/") : path).replace(/\/$/u, "");
}
