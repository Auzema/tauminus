// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { AnnotationMode, getDocument, PDFWorker } from "pdfjs-dist";
// Vite imports the packaged worker URL without executing it in the workbench.
// oxlint-disable-next-line import/default
import workerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";
import type { PDFPageProxy } from "pdfjs-dist/types/src/display/api";

// Use a dedicated local worker even on custom-protocol WebViews. Only the
// rasterized page reaches the work area. No viewer, forms or link layer runs.
export function openPdf(bytes: Uint8Array) {
  const port = new Worker(workerUrl, { type: "module" });
  const worker = PDFWorker.create({ port });
  const task = getDocument({
    data: bytes.slice(),
    worker,
    wasmUrl: new URL(`${import.meta.env.BASE_URL}pdf-decoders/`, document.baseURI).href,
    useWorkerFetch: false,
    useWasm: false,
    enableXfa: false,
    maxImageSize: 16 * 1024 * 1024,
    canvasMaxAreaInBytes: 64 * 1024 * 1024,
    verbosity: 0,
  });
  const failure = new Promise<never>((_, reject) => {
    port.addEventListener("error", () => reject(new Error("PDF worker unavailable.")), {
      once: true,
    });
  });
  const release = () => {
    if (worker.destroyed) return;
    worker.destroy();
    port.terminate();
  };
  return {
    document: Promise.race([task.promise, failure]),
    close() {
      // An interrupted worker may never acknowledge teardown.
      const deadline = window.setTimeout(release, 1000);
      const finish = () => {
        window.clearTimeout(deadline);
        release();
      };
      void task.destroy().then(finish, finish);
    },
  };
}

/** Limit backing-store dimensions even when the document declares a huge page. */
export function paintPdfPage(page: PDFPageProxy, canvas: HTMLCanvasElement) {
  const size = page.getViewport({ scale: 1 });
  if (![size.width, size.height].every((n) => Number.isFinite(n) && n > 0)) {
    throw new Error("Invalid PDF page dimensions.");
  }
  const scale = Math.min(2, 2048 / Math.max(size.width, size.height));
  const viewport = page.getViewport({ scale });
  canvas.width = Math.max(1, Math.ceil(viewport.width));
  canvas.height = Math.max(1, Math.ceil(viewport.height));
  // Paint saved appearances into the page bitmap without mounting an interactive annotation layer.
  return page.render({ canvas, viewport, annotationMode: AnnotationMode.ENABLE });
}
