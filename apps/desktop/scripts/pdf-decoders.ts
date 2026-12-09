// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import type { Plugin } from "vite";

const require = createRequire(import.meta.url);
const files = [
  "jbig2_nowasm_fallback.js",
  "openjpeg_nowasm_fallback.js",
  "LICENSE_JBIG2",
  "LICENSE_OPENJPEG",
  "LICENSE_PDFJS_JBIG2",
  "LICENSE_PDFJS_OPENJPEG",
];

function readAsset(name: string) {
  return readFileSync(require.resolve(`pdfjs-dist/wasm/${name}`));
}

/** PDF.js dynamically imports the fallbacks by their original names from wasmUrl. */
export function pdfDecoders(): Plugin {
  return {
    name: "pdf-image-decoders",
    generateBundle() {
      for (const name of files) {
        this.emitFile({ type: "asset", fileName: `pdf-decoders/${name}`, source: readAsset(name) });
      }
    },
    configureServer(server) {
      server.middlewares.use(`${server.config.base}pdf-decoders`, (request, response, next) => {
        const name = files.find((file) => request.url === `/${file}`);
        if (!name) return next();
        response.setHeader("Content-Type", name.endsWith(".js") ? "text/javascript" : "text/plain");
        response.end(readAsset(name));
      });
    },
  };
}
