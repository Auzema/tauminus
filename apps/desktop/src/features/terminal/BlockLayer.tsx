// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type RefObject, useEffect, useRef, useState } from "react";

import { Check, Copy, ScrollMark } from "@/design/icons.tsx";

import type { BlockView, TerminalController } from "./controller.ts";

/**
 * Hovering a finished command shows it as one block: a quiet tint over its
 * rows and, at the right of its first row, its folder, run time and status
 * with Copy command and Copy output. The rows stay the terminal's own; only
 * the shell's marks (OSC 133) say where a block starts and ends.
 */
export function BlockLayer({
  controller,
  area,
}: {
  controller: TerminalController;
  /** The element the pointer moves over; the layer is placed inside it. */
  area: RefObject<HTMLDivElement | null>;
}) {
  const [hovered, setHovered] = useState<
    { block: BlockView; top: number; cell: number } | undefined
  >();
  const [copied, setCopied] = useState<{ id: number; part: "command" | "output" }>();
  const pointer = useRef<{ x: number; y: number } | undefined>(undefined);

  useEffect(() => {
    const root = area.current;
    if (!root) return undefined;
    const update = () => {
      const at = pointer.current;
      const screen = controller.terminal.element?.querySelector(".xterm-screen");
      const block = at ? controller.blockAtPoint(at.x, at.y) : undefined;
      if (!block || !root || !screen) {
        setHovered(undefined);
        return;
      }
      const offset = screen.getBoundingClientRect().top - root.getBoundingClientRect().top;
      setHovered((last) => {
        const cell = controller.cellSize().height;
        if (
          last &&
          last.block.id === block.id &&
          last.block.firstRow === block.firstRow &&
          last.block.rows === block.rows &&
          last.top === offset &&
          last.cell === cell
        )
          return last;
        return { block, top: offset, cell };
      });
    };
    const move = (event: PointerEvent) => {
      pointer.current = { x: event.clientX, y: event.clientY };
      update();
    };
    const leave = () => {
      pointer.current = undefined;
      setHovered(undefined);
    };
    root.addEventListener("pointermove", move);
    root.addEventListener("pointerleave", leave);
    const scrolled = controller.terminal.onScroll(update);
    const written = controller.terminal.onWriteParsed(update);
    return () => {
      root.removeEventListener("pointermove", move);
      root.removeEventListener("pointerleave", leave);
      scrolled.dispose();
      written.dispose();
    };
  }, [area, controller]);

  if (!hovered) return null;
  const { block, top, cell } = hovered;
  const done = copied?.id === block.id ? copied.part : undefined;
  const first = Math.max(0, block.firstRow);
  const last = Math.min(controller.terminal.rows - 1, block.firstRow + block.rows - 1);
  if (last < first) return null;
  const copy = (part: "command" | "output") => {
    void controller
      .copyBlock(block.id, part)
      .then((ok) => setCopied(ok ? { id: block.id, part } : undefined));
  };
  return (
    <>
      <div
        aria-hidden
        className="tm-block-tint"
        style={{ top: top + first * cell, height: (last - first + 1) * cell }}
      />
      {block.firstRow >= 0 && (
        <section
          className="tm-block-bar"
          aria-label={`Command${block.place ? ` in ${block.place}` : ""}${block.time ? `, ran in ${block.time}` : ""}`}
          style={{ top: top + block.firstRow * cell }}
        >
          <span className="tm-block-head">
            {block.place}
            {block.time && <span> ({block.time})</span>}
            {block.exit !== undefined && block.exit !== 0 && (
              <span className="tm-block-failed"> exit {block.exit}</span>
            )}
          </span>
          <button
            type="button"
            aria-label="Copy command"
            title="Copy command"
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => copy("command")}
          >
            {done === "command" ? <Check aria-hidden /> : <Copy aria-hidden />}
          </button>
          {block.hasOutput && (
            <button
              type="button"
              aria-label="Copy output"
              title="Copy output"
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => copy("output")}
            >
              {done === "output" ? <Check aria-hidden /> : <ScrollMark aria-hidden />}
            </button>
          )}
        </section>
      )}
    </>
  );
}
