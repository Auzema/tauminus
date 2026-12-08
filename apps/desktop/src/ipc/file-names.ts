// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

export function numberedCopyName(original: string, number: number, folder = false): string {
  const archive = /\.tar\.(?:gz|bz2|xz|zst)$/iu.exec(original);
  const dot = folder ? -1 : (archive?.index ?? original.lastIndexOf("."));
  const stem = dot > 0 ? original.slice(0, dot) : original;
  const extension = dot > 0 ? original.slice(dot) : "";
  return `${stem} (${number})${extension}`;
}
