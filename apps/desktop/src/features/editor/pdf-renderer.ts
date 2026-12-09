// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { AnnotationMode, getDocument, PDFWorker } from "pdfjs-dist";
// Bundle the patched PDF.js worker separately from the workbench.
// oxlint-disable-next-line import/default
import workerUrl from "pdfjs-dist/build/pdf.worker.mjs?worker&url";
import type { PDFPageProxy } from "pdfjs-dist/types/src/display/api";

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

// PDF.js can resolve RenderTask.promise with the operators received so far
// when the operator stream fails after StartRenderPage. Observe that same
// worker failure for its originating page, including during page navigation.
class PreviewWorker extends Worker {
  readonly #pages = new Map<number, number>();
  readonly #failures = new Map<number, "image-limit" | "error">();
  readonly pageErrors = {
    get: (page: number) => this.#failures.get(page),
    subscribe: (onChange: () => void) => {
      this.addEventListener("pageerror", onChange);
      return () => this.removeEventListener("pageerror", onChange);
    },
  };

  constructor() {
    super(workerUrl, { type: "module" });
    this.addEventListener("message", ({ data }) => {
      const page = this.#pages.get(data.streamId);
      if (page === undefined || !data.stream) return;
      // PDF.js StreamKind.ERROR is distinct from a cancelled render on navigation.
      if (data.stream === 5 && data.reason?.name !== "AbortException") {
        this.#failures.set(
          page,
          data.reason?.message === "Image exceeded maximum allowed size and was removed."
            ? "image-limit"
            : "error",
        );
        this.dispatchEvent(new Event("pageerror"));
      }
      // PDF.js closes a stream or sends a reason when it fails or is cancelled.
      if (data.stream === 2 || data.stream === 3 || data.reason) this.#pages.delete(data.streamId);
    });
  }

  override postMessage(message: unknown, options?: Transferable[] | StructuredSerializeOptions) {
    if (
      isRecord(message) &&
      message["action"] === "GetOperatorList" &&
      typeof message["streamId"] === "number" &&
      isRecord(message["data"]) &&
      typeof message["data"]["pageIndex"] === "number"
    ) {
      this.#pages.set(message["streamId"], message["data"]["pageIndex"] + 1);
    }
    if (Array.isArray(options)) super.postMessage(message, options);
    else super.postMessage(message, options);
  }
}

// Use a dedicated local worker even on custom-protocol WebViews. Only the
// rasterized page reaches the work area. No viewer, forms or link layer runs.
export function openPdf(bytes: Uint8Array) {
  const port = new PreviewWorker();
  const worker = PDFWorker.create({ port });
  const task = getDocument({
    data: bytes.slice(),
    worker,
    wasmUrl: new URL(`${import.meta.env.BASE_URL}pdf-decoders/`, document.baseURI).href,
    useWorkerFetch: false,
    useWasm: false,
    enableXfa: false,
    maxImageSize: 16 * 1024 * 1024,
    // Make the operator stream report skipped images and missing resources.
    stopAtErrors: true,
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
    pageErrors: port.pageErrors,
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
