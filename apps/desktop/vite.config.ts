// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { execFileSync } from "node:child_process";
import babel from "@rolldown/plugin-babel";
import tailwindcss from "@tailwindcss/vite";
import react, { reactCompilerPreset } from "@vitejs/plugin-react";
import { defineConfig } from "vite";
import { grammarTables } from "./scripts/grammar-tables.ts";
import { pdfDecoders } from "./scripts/pdf-decoders.ts";

// Port and watch settings follow the Tauri Vite template: the Tauri CLI
// expects a fixed dev server port and rebuilds Rust on its own.
function revision(): string {
  try {
    return execFileSync("git", ["rev-parse", "--short=12", "HEAD"], {
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
  } catch {
    return "unknown";
  }
}

export default defineConfig({
  define: { TAUMINUS_BUILD_REVISION: JSON.stringify(revision()) },
  plugins: [
    react(),
    babel({ presets: [reactCompilerPreset()] }),
    tailwindcss(),
    grammarTables(),
    pdfDecoders(),
  ],
  resolve: {
    tsconfigPaths: true,
  },
  clearScreen: false,
  // The player worker's packages, and the editor's, which load on first use,
  // bundled when the dev server starts: found later, when a worker first loads
  // or a file first opens, they make Vite reload the page. Development only;
  // the build still splits them into chunks loaded on demand.
  optimizeDeps: {
    include: [
      "pdfjs-dist",
      "@xterm/headless",
      "@xterm/addon-serialize",
      "@xterm/addon-unicode11",
      "@codemirror/commands",
      "@codemirror/language",
      "@codemirror/search",
      "@codemirror/state",
      "@codemirror/view",
      "@lezer/highlight",
      "@codemirror/lang-css",
      "@codemirror/lang-go",
      "@codemirror/lang-html",
      "@codemirror/lang-javascript",
      "@codemirror/lang-json",
      "@codemirror/lang-markdown",
      "@codemirror/lang-python",
      "@codemirror/lang-rust",
      "@codemirror/lang-sql",
      "@codemirror/lang-yaml",
      "@codemirror/legacy-modes/mode/shell",
      "@codemirror/legacy-modes/mode/toml",
    ],
  },
  server: {
    port: 1420,
    strictPort: true,
    watch: { ignored: ["**/src-tauri/**"] },
  },
  build: {
    sourcemap: true,
    // A size budget rather than a silenced warning: the app loads from disk,
    // so the cost is parse time, and growth past 800 kB should be noticed.
    chunkSizeWarningLimit: 800,
    rolldownOptions: {
      output: {
        codeSplitting: {
          // The editor, Compare and the inspector's diff each load the editor
          // theme and what it imports: CodeMirror's view, state and language
          // with their Lezer support. Left to itself, the bundler splits that
          // core by which lazy chunks reach each module (search needs no
          // language, a language needs no theme), so every first open fetched
          // three files that compress worse apart and import from each other.
          // One chunk; search and the languages load after it anyway. The
          // group follows the theme's imports, so the theme imports nothing
          // the app loads at start (bundle.test.ts checks both).
          groups: [
            { name: "codemirror-core", test: /[\\/]src[\\/]features[\\/]editor[\\/]theme\.ts$/u },
          ],
        },
      },
    },
  },
});
