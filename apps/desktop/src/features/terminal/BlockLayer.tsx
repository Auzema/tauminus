// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type RefObject, useEffect, useRef, useState } from "react";

import { Check, Copy, ScrollMark } from "@/design/icons.tsx";

import type { BlockView, TerminalController } from "./controller.ts";
import "./blocks.css";

/**
 * Hovering a finished command shows it as one block: a quiet tint over its
 * rows and, at the right of its first row, its folder, run time and status
 * with Copy command and Copy output. A block chosen by a jump between
 * commands shows the same way until the pointer moves over another. When a
 * block's command line has scrolled above the view while its output still
 * fills it, a header at the top keeps the command in sight; a click scrolls
 * back to it. The rows stay the terminal's own; only the shell's marks
 * (OSC 133) say where a block starts and ends.
 */
export function BlockLayer({
  controller,
  area,
}: {
  controller: TerminalController;
  /** The element the pointer moves over; the layer is placed inside it. */
  area: RefObject<HTMLDivElement | null>;
}) {
  const [shown, setShown] = useState<Shown>({});
  const [copied, setCopied] = useState<{ id: number; part: "command" | "output" }>();
  // Each message has its own count, so the same copy again is said again.
  const [said, setSaid] = useState<{ text: string; count: number }>({ text: "", count: 0 });
  const wheelRest = useRef(0);
  const pointer = useRef<{ x: number; y: number } | undefined>(undefined);

  useEffect(() => {
    const root = area.current;
    if (!root) return undefined;
    const measure = () => {
      const at = pointer.current;
      const block = (at && controller.blockAtPoint(at.x, at.y)) || controller.chosenBlock;
      const sticky = controller.stickyBlock();
      const screen = controller.terminal.element?.querySelector(".xterm-screen");
      let next: Shown = {};
      // Layout is read only when there is something to place.
      if (screen && (block || sticky)) {
        const grid = screen.getBoundingClientRect();
        const cell = controller.cellSize();
        const buffer = controller.terminal.buffer.active;
        const line =
          block && block.firstRow >= 0 && buffer.getLine(buffer.viewportY + block.firstRow);
        // A wide glyph also occupies the cell after its start.
        let end = 0;
        if (line) {
          const cellData = buffer.getNullCell();
          for (let col = line.length - 1; col >= 0; col--) {
            const char = line.getCell(col, cellData);
            if (char?.getChars().trim()) {
              end = col + char.getWidth();
              break;
            }
          }
        }
        next = {
          ...(block ? { block } : {}),
          ...(sticky ? { sticky } : {}),
          top: grid.top - root.getBoundingClientRect().top,
          cell: cell.height,
          space: Math.floor(grid.width - end * cell.width),
        };
      }
      // The same view keeps the same state: writes come often.
      setShown((last) => (same(last, next) ? last : next));
    };
    // One measure per frame, however many writes and scrolls it had.
    let frame = 0;
    const update = () => {
      if (frame === 0) {
        frame = requestAnimationFrame(() => {
          frame = 0;
          measure();
        });
      }
    };
    const move = (event: PointerEvent) => {
      pointer.current = { x: event.clientX, y: event.clientY };
      update();
    };
    const leave = () => {
      pointer.current = undefined;
      update();
    };
    // A jump shows its block even under a resting pointer, until it moves.
    const chosenNow = () => {
      if (controller.chosenBlock) pointer.current = undefined;
      update();
    };
    update();
    root.addEventListener("pointermove", move);
    root.addEventListener("pointerleave", leave);
    const scrolled = controller.terminal.onScroll(update);
    const written = controller.terminal.onWriteParsed(update);
    const resized = controller.terminal.onResize(update);
    const chosen = controller.onChosen(chosenNow);
    return () => {
      cancelAnimationFrame(frame);
      root.removeEventListener("pointermove", move);
      root.removeEventListener("pointerleave", leave);
      scrolled.dispose();
      written.dispose();
      resized.dispose();
      chosen();
    };
  }, [area, controller]);

  // The tick goes back to the copy icon, and the message goes.
  useEffect(() => {
    if (!copied && !said.text) return undefined;
    const timer = setTimeout(() => {
      setCopied(undefined);
      setSaid((last) => ({ text: "", count: last.count }));
    }, 1500);
    return () => clearTimeout(timer);
  }, [copied, said]);

  const { block, sticky, top = 0, cell = 0 } = shown;
  const copy = (id: number, part: "command" | "output") => {
    void controller.copyBlock(id, part).then((result) => {
      setCopied(result === "copied" ? { id, part } : undefined);
      const text =
        result === "copied"
          ? `Copied ${part}`
          : result === "blank"
            ? "Nothing to copy: it is blank"
            : "Could not copy to the clipboard";
      setSaid((last) => ({ text, count: last.count + 1 }));
    });
  };
  const first = block ? Math.max(0, block.firstRow) : 0;
  const last = block ? Math.min(controller.terminal.rows - 1, block.firstRow + block.rows - 1) : -1;
  const done = block && copied?.id === block.id ? copied.part : undefined;
  return (
    <>
      {/* Says what a click copied; not a status landmark, so a pane per tab adds none. */}
      <span className="sr-only" aria-live="polite">
        <span key={said.count}>{said.text}</span>
      </span>
      {block && last >= first && (
        <div
          aria-hidden
          className="tm-block-tint"
          style={{ top: top + first * cell, height: (last - first + 1) * cell }}
        />
      )}
      {block && block.firstRow >= 0 && block.firstRow < controller.terminal.rows && (
        <div
          role="toolbar"
          className="tm-block-bar"
          aria-label={label(block)}
          style={{
            top: top + block.firstRow * cell,
            height: cell,
            maxWidth: `clamp(4rem, ${shown.space}px, 18rem)`,
          }}
        >
          <Head block={block} />
          <button
            type="button"
            aria-label="Copy command"
            title="Copy command"
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => copy(block.id, "command")}
          >
            {done === "command" ? <Check aria-hidden /> : <Copy aria-hidden />}
          </button>
          {block.hasOutput && (
            <button
              type="button"
              aria-label="Copy output"
              title="Copy output"
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => copy(block.id, "output")}
            >
              {done === "output" ? <Check aria-hidden /> : <ScrollMark aria-hidden />}
            </button>
          )}
        </div>
      )}
      {sticky && (
        // The strip lets the wheel and a selection through to the terminal;
        // only its command line takes a click.
        <div
          className="tm-block-sticky"
          style={{
            top,
            height: cell,
            fontFamily: controller.terminal.options.fontFamily,
            fontSize: controller.terminal.options.fontSize,
          }}
        >
          <button
            type="button"
            tabIndex={-1}
            className="tm-block-sticky-command"
            aria-label={`Scroll to ${sticky.command}: ${label(sticky.block)}${failed(sticky.block)}`}
            title="Scroll to the command"
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => controller.showBlock(sticky.block.id)}
            onWheel={(event) => {
              // The wheel over the command scrolls the terminal, as it does elsewhere.
              const rows =
                event.deltaMode === WheelEvent.DOM_DELTA_LINE
                  ? event.deltaY
                  : event.deltaMode === WheelEvent.DOM_DELTA_PAGE
                    ? event.deltaY * controller.terminal.rows
                    : event.deltaY / (cell || 1);
              // Small steps (a touchpad's) add up to a line, as they do in the terminal.
              const total = rows + wheelRest.current;
              const whole = Math.trunc(total);
              wheelRest.current = total - whole;
              if (whole !== 0) controller.terminal.scrollLines(whole);
            }}
          >
            {sticky.command}
          </button>
          <Head block={sticky.block} />
        </div>
      )}
    </>
  );
}

interface Shown {
  readonly block?: BlockView;
  readonly sticky?: { block: BlockView; command: string };
  readonly top?: number;
  readonly cell?: number;
  readonly space?: number;
}

function same(a: Shown, b: Shown): boolean {
  return (
    // A hidden pane measures NaN, which is never `===` itself.
    Object.is(a.top, b.top) &&
    Object.is(a.cell, b.cell) &&
    Object.is(a.space, b.space) &&
    sameBlock(a.block, b.block) &&
    sameBlock(a.sticky?.block, b.sticky?.block) &&
    a.sticky?.command === b.sticky?.command
  );
}

function sameBlock(a: BlockView | undefined, b: BlockView | undefined): boolean {
  if (!a || !b) return a === b;
  return (
    a.id === b.id &&
    a.firstRow === b.firstRow &&
    a.rows === b.rows &&
    a.exit === b.exit &&
    a.hasOutput === b.hasOutput
  );
}

function failed(block: BlockView): string {
  return block.exit !== undefined && block.exit !== 0 ? `, exit ${block.exit}` : "";
}

function label(block: BlockView): string {
  return `Command${block.place ? ` in ${block.place}` : ""}${block.time ? `, ran in ${block.time}` : ""}`;
}

/** The block's folder, run time and a failed exit. */
function Head({ block }: { block: BlockView }) {
  return (
    <span className="tm-block-head">
      {block.place && <span className="tm-block-place">{block.place}</span>}
      {block.time && <span className="tm-block-time"> ({block.time})</span>}
      {block.exit !== undefined && block.exit !== 0 && (
        <span className="tm-block-failed"> exit {block.exit}</span>
      )}
    </span>
  );
}
