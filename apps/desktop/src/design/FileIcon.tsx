// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { CSSProperties } from "react";

// Only registry values can reach the mask URL. A suffix never grants a file capability.
const marks = [
  ["typescript-test", "ts", /\.(spec|test)\.[cm]?tsx?$/u],
  ["javascript-test", "js", /\.(spec|test)\.[cm]?jsx?$/u],
  ["key", "key", /^id_(?!.*\.pub$)|\.(pem|key)$/u],
  ["typescript", "ts", /\.[cm]?ts$/u],
  ["typescript-react", "ts", /\.tsx$/u],
  ["javascript", "js", /\.[cm]?js$/u],
  ["javascript-react", "js", /\.jsx$/u],
  ["rust", "rs", /\.rs$/u],
  ["python", "py", /\.py$/u],
  ["bash", "sh", /\.(sh|bash|zsh)$/u],
  ["json", "json", /\.jsonc?$/u],
  ["markdown", "md", /\.(md|markdown)$/u],
  ["csv", "cfg", /\.csv$/u],
  [
    "config",
    "cfg",
    /^(config|makefile|known_hosts|\.env(?:\..*)?)$|\.(ya?ml|toml|conf|env|ini|lock|gitconfig|gitignore)$/u,
  ],
  ["zip", "json", /\.(gz|tgz|zip|tar|7z|jar)$/u],
  ["image", "rs", /\.(png|jpe?g|gif|webp|avif|bmp|ico|svg|tiff?)$/u],
  ["text", "md", /\.txt$/u],
  ["log", "md", /\.log$/u],
  ["pdf", "rs", /\.pdf$/u],
  ["go", "py", /\.go$/u],
  ["c", "ts", /\.[ch]$/u],
  ["cpp", "ts", /\.(cpp|hpp)$/u],
  ["java", "rs", /\.java$/u],
  ["ruby", "rs", /\.rb$/u],
  ["php", "ts", /\.php$/u],
  ["css", "ts", /\.css$/u],
  ["html", "rs", /\.html?$/u],
  ["binary", "cfg", /\.exe$/u],
] as const;

export function fileMark(name: string) {
  const lower = name.toLowerCase();
  const match = marks.find(([, , pattern]) => pattern.test(lower));
  return match ? { glyph: match[0], tone: match[1] } : { glyph: "_file", tone: null };
}

/** Catppuccin file marks use the shared monochrome mask and theme colors. */
export function FileIcon({ name }: { name: string }) {
  const { glyph, tone } = fileMark(name);
  const style = {
    width: 16,
    height: 16,
    "--tm-mark-src": `url("/file-icons/${glyph}.svg")`,
    "--tm-mark-tone": tone ? `var(--tm-fi-${tone})` : "var(--tm-muted)",
  } as CSSProperties;
  return (
    <span
      className="tm-mark tm-mark-mono"
      aria-hidden="true"
      data-file-icon={glyph}
      style={style}
    />
  );
}
