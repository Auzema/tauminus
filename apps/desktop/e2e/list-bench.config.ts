// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { defineConfig, mergeConfig } from "vite";
import desktop from "../vite.config.ts";

export default mergeConfig(
  desktop,
  defineConfig({
    build: {
      outDir: "../../target/list-bench/dist",
      rolldownOptions: {
        input: { index: "index.html", "list-performance": "e2e/fixtures/list-performance.ts" },
        preserveEntrySignatures: "strict",
        output: {
          entryFileNames: (chunk) =>
            chunk.name === "list-performance" ? "list-performance.js" : "assets/[name]-[hash].js",
        },
      },
    },
  }),
);
