// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { PDFDocumentProxy, RenderTask } from "pdfjs-dist/types/src/display/api";

import { Button } from "@/design/Button.tsx";

import type * as RendererModule from "./pdf-renderer.ts";

type Renderer = typeof RendererModule;
interface OpenPdf {
  document: PDFDocumentProxy;
  renderer: Renderer;
  pageErrors: ReturnType<Renderer["openPdf"]>["pageErrors"];
}

export function PdfPreview({ bytes, name }: { bytes: Uint8Array; name: string }) {
  const [pdf, setPdf] = useState<OpenPdf>();
  const [error, setError] = useState("");
  const [number, setNumber] = useState(1);
  useEffect(() => {
    let closed = false;
    let handle: ReturnType<Renderer["openPdf"]> | undefined;
    async function open() {
      try {
        const renderer = await import("./pdf-renderer.ts");
        if (closed) return;
        handle = renderer.openPdf(bytes);
        const document = await handle.document;
        if (!closed) setPdf({ document, renderer, pageErrors: handle.pageErrors });
      } catch (cause) {
        handle?.close();
        handle = undefined;
        if (!closed)
          setError(
            cause instanceof Error && cause.name === "PasswordException"
              ? "This PDF requires a password."
              : "This PDF could not be opened.",
          );
      }
    }
    void open();
    return () => {
      closed = true;
      handle?.close();
    };
  }, [bytes]);

  if (error)
    return (
      <p role="alert" className="tm-editor-empty">
        {error}
      </p>
    );
  if (!pdf) return <output className="tm-editor-empty">Opening PDF…</output>;
  const pages = pdf.document.numPages;
  return (
    <section className="tm-editor-pdf" aria-label={`PDF preview of ${name}`}>
      <div className="tm-editor-pdf-controls">
        <Button size="sm" disabled={number === 1} onClick={() => setNumber(number - 1)}>
          Previous page
        </Button>
        <output>
          Page {number} of {pages}
        </output>
        <Button size="sm" disabled={number === pages} onClick={() => setNumber(number + 1)}>
          Next page
        </Button>
      </div>
      <PdfPage key={number} pdf={pdf} number={number} />
    </section>
  );
}

function PdfPage({ pdf, number }: { pdf: OpenPdf; number: number }) {
  const canvas = useRef<HTMLCanvasElement>(null);
  const [paintState, setPaintState] = useState<"loading" | "ready" | "error">("loading");
  const pageError = useSyncExternalStore(pdf.pageErrors.subscribe, () =>
    pdf.pageErrors.get(number),
  );
  const state = pageError ?? paintState;
  useEffect(() => {
    const target = canvas.current;
    let closed = false;
    let render: RenderTask | undefined;
    let page: Awaited<ReturnType<PDFDocumentProxy["getPage"]>> | undefined;
    async function paint() {
      try {
        page = await pdf.document.getPage(number);
        if (closed || !target) return;
        render = pdf.renderer.paintPdfPage(page, target);
        await render.promise;
        if (!closed) setPaintState("ready");
      } catch {
        if (!closed) setPaintState("error");
      }
    }
    void paint();
    return () => {
      closed = true;
      render?.cancel();
      page?.cleanup();
    };
  }, [pdf, number]);
  return (
    <div className="tm-editor-pdf-page">
      {state === "loading" && <output>Rendering page…</output>}
      {state === "error" && <p role="alert">This PDF page could not be rendered.</p>}
      {state === "image-limit" && (
        <p role="alert">
          This page contains an image larger than the preview limit of 16,777,216 pixels.
        </p>
      )}
      <canvas
        ref={canvas}
        hidden={state !== "ready"}
        // Canvas exposes the rasterized document page as one accessible image.
        // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role
        role="img"
        aria-label={`PDF page ${number}`}
      />
    </div>
  );
}
