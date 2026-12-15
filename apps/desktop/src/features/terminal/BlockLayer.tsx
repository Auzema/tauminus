// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type RefObject, useEffect, useRef, useState, useSyncExternalStore } from "react";

import { Check, Copy, FileText, ScrollMark } from "@/design/icons.tsx";

import type { BlockView, TerminalController } from "./controller.ts";
import "./blocks.css";

/**
 * Hovering a finished command shows it as one block: a quiet tint over its
 * rows and, in the space beside its text, its folder, run time and status
 * with Copy command and Copy output, and Open output when the command's
 * full output was kept with its history. A block chosen by a jump between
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
  const feedback = useSyncExternalStore(controller.subscribe, controller.getBlockCopy);
  const wheelRest = useRef(0);
  const pointer = useRef<{ x: number; y: number } | undefined>(undefined);

  useEffect(() => {
    const root = area.current;
    if (!root) return undefined;
    let obstacles: Element[] = [];
    const measure = () => {
      const at = pointer.current;
      const selected = controller.chosenBlock;
      const sticky = controller.stickyBlock();
      const screen = controller.terminal.element?.querySelector(".xterm-screen");
      const grid = at || selected || sticky ? screen?.getBoundingClientRect() : undefined;
      // The controls can extend into the pane padding. Keep tracking their
      // terminal row all the way across the gap and onto either button.
      const block =
        (at &&
          grid &&
          controller.blockAtPoint(Math.max(grid.left, Math.min(at.x, grid.right)), at.y)) ||
        selected;
      let next: Shown = {};
      if (grid && (block || sticky)) {
        const pane = root.getBoundingClientRect();
        const cell = controller.cellSize();
        next = {
          ...(block ? { block } : {}),
          ...(sticky ? { sticky } : {}),
          top: grid.top - pane.top,
          cell: cell.height,
          ...(block &&
          block.rows > 0 &&
          block.firstRow >= 0 &&
          block.firstRow < controller.terminal.rows
            ? {
                bar: placeActions(
                  controller,
                  block,
                  grid,
                  pane,
                  cell,
                  obstacles.map((element) => element.getBoundingClientRect()),
                ),
              }
            : {}),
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
    root.addEventListener("pointermove", move);
    root.addEventListener("pointerleave", leave);
    // A badge can appear, move or change its label under a resting pointer.
    // Watch direct overlays only, never the renderer inside the xterm host.
    const containers = [root, root.parentElement, root.closest("[data-split-root]")].filter(
      (container): container is Element => container !== null,
    );
    const sizes = new ResizeObserver(update);
    const positions = new MutationObserver(update);
    const refresh = () => {
      sizes.disconnect();
      positions.disconnect();
      obstacles = containers.flatMap((container) =>
        Array.from(container.children).filter((child) => child.hasAttribute("data-block-obstacle")),
      );
      for (const obstacle of obstacles) {
        sizes.observe(obstacle);
        if (obstacle.hasAttribute("data-dodge")) {
          positions.observe(obstacle, {
            attributes: true,
            attributeFilter: ["data-dodge", "data-dodge-controls", "style"],
          });
        }
      }
      update();
    };
    const overlays = new MutationObserver(refresh);
    for (const container of containers) {
      overlays.observe(container, {
        childList: true,
        attributes: true,
        attributeFilter: ["data-broadcast", "data-share-preview"],
      });
    }
    refresh();
    const scrolled = controller.terminal.onScroll(update);
    const written = controller.terminal.onWriteParsed(update);
    const resized = controller.terminal.onResize(update);
    const chosen = controller.onChosen(chosenNow);
    return () => {
      cancelAnimationFrame(frame);
      root.removeEventListener("pointermove", move);
      root.removeEventListener("pointerleave", leave);
      overlays.disconnect();
      positions.disconnect();
      sizes.disconnect();
      scrolled.dispose();
      written.dispose();
      resized.dispose();
      chosen();
    };
  }, [area, controller]);

  // The tick goes back to the copy icon, and the message goes.
  useEffect(() => {
    if (!feedback) return undefined;
    const timer = setTimeout(
      () => controller.clearBlockCopy(feedback),
      feedback.result === "copied" ? 1500 : 5000,
    );
    return () => clearTimeout(timer);
  }, [controller, feedback]);

  const gutter = shown.bar?.gutterRows;
  const { block, sticky, top = 0, cell = 0 } = shown;
  const text =
    feedback?.result === "copied"
      ? `Copied ${feedback.part}`
      : feedback?.result === "blank"
        ? "Nothing to copy: it is blank"
        : feedback?.result === "failed"
          ? "Could not copy to the clipboard"
          : "";
  const first = block ? Math.max(0, block.firstRow) : 0;
  const last = block ? Math.min(controller.terminal.rows - 1, block.firstRow + block.rows - 1) : -1;
  const done =
    block && feedback?.id === block.id && feedback.result === "copied" ? feedback.part : undefined;
  return (
    <>
      <span
        data-block-feedback
        className={feedback ? "tm-block-feedback" : "sr-only"}
        aria-live="polite"
        aria-atomic="true"
      >
        <span key={feedback?.attempt}>{text}</span>
      </span>
      {block && last >= first && (
        <div
          aria-hidden
          className="tm-block-tint"
          style={{ top: top + first * cell, height: (last - first + 1) * cell }}
        />
      )}
      {block && shown.bar && (
        <div
          role="toolbar"
          className={shown.bar.compact ? "tm-block-bar tm-block-compact" : "tm-block-bar"}
          aria-label={label(block) + failed(block)}
          aria-orientation={gutter ? "vertical" : undefined}
          data-tip-bounds={gutter ? "" : undefined}
          style={{
            top: top + shown.bar.row * cell,
            height: (gutter ?? 1) * cell,
            right: shown.bar.right,
            width: gutter ? shown.bar.width : undefined,
            maxWidth: `min(18rem, ${shown.bar.width}px)`,
          }}
        >
          <Head block={block} />
          <button
            type="button"
            aria-label="Copy command"
            data-tip={gutter && block.exit ? "Copy command" + failed(block) : undefined}
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => void controller.copyBlock(block.id, "command")}
          >
            {done === "command" ? <Check aria-hidden /> : <Copy aria-hidden />}
          </button>
          {block.hasOutput && (
            <button
              type="button"
              aria-label="Copy output"
              data-tip={gutter && block.exit ? "Copy output" + failed(block) : undefined}
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => void controller.copyBlock(block.id, "output")}
            >
              {done === "output" ? <Check aria-hidden /> : <ScrollMark aria-hidden />}
            </button>
          )}
          {block.fullOutput && (
            <button
              type="button"
              aria-label="Open output"
              data-tip={gutter && block.exit ? "Open output" + failed(block) : undefined}
              onMouseDown={(event) => event.preventDefault()}
              onClick={() => controller.openBlockOutput(block.id)}
            >
              <FileText aria-hidden />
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
  readonly bar?: {
    row: number;
    right: number;
    width: number;
    compact?: boolean;
    gutterRows?: number;
  };
  readonly block?: BlockView;
  readonly sticky?: { block: BlockView; command: string };
  readonly top?: number;
  readonly cell?: number;
}

function same(a: Shown, b: Shown): boolean {
  return (
    // A hidden pane measures NaN, which is never `===` itself.
    Object.is(a.top, b.top) &&
    Object.is(a.cell, b.cell) &&
    a.bar?.row === b.bar?.row &&
    a.bar?.right === b.bar?.right &&
    a.bar?.width === b.bar?.width &&
    a.bar?.compact === b.bar?.compact &&
    a.bar?.gutterRows === b.bar?.gutterRows &&
    sameBlock(a.block, b.block) &&
    sameBlock(a.sticky?.block, b.sticky?.block) &&
    a.sticky?.command === b.sticky?.command
  );
}

/** Use blank cells on the command row first, then the rest of its visible block. */
function placeActions(
  controller: TerminalController,
  block: BlockView,
  grid: DOMRect,
  pane: DOMRect,
  size: { width: number; height: number },
  obstacles: readonly DOMRect[],
): NonNullable<Shown["bar"]> {
  const { terminal } = controller;
  const buffer = terminal.buffer.active;
  const cell = buffer.getNullCell();
  // 22 px per button, 2 px gaps, padding and room for a failed exit code.
  const buttons = 1 + Number(block.hasOutput) + Number(block.fullOutput !== undefined);
  const minimum = 14 + 24 * buttons + (block.exit ? 7 * `exit ${block.exit}`.length : 0);
  const gutter = Math.max(0, pane.right - grid.right);
  // A recording badge and the pane controls can sit on different rows.
  const reserved = (row: number, rows = 1) => {
    const top = grid.top + row * size.height;
    let inset = 0;
    for (const box of obstacles) {
      if (top < box.bottom && top + rows * size.height > box.top) {
        inset = Math.max(inset, pane.right - box.left);
      }
    }
    // Centered badges can start between CSS pixels after translation.
    return Math.ceil(inset);
  };
  const last = Math.min(terminal.rows - 1, block.firstRow + block.rows - 1);
  const cursor = buffer.baseY + buffer.cursorY - buffer.viewportY;
  let best = { row: block.firstRow, right: gutter, width: 0 };
  for (let row = block.firstRow; row <= last; row++) {
    const line = buffer.getLine(buffer.viewportY + row);
    if (!line) continue;
    // A wide glyph occupies its following cell, even though that cell has no text.
    let column = Math.min(line.length, terminal.cols);
    while (column > 0) {
      const occupied = line.getCell(column - 1, cell);
      if (occupied && occupied.getCode() !== 0) {
        column += occupied.getWidth() - 1;
        break;
      }
      column--;
    }
    if (row === cursor) {
      column = Math.max(column, buffer.cursorX + 1);
    }
    const inset = reserved(row);
    const right = Math.max(gutter, inset);
    const available = pane.right - grid.left - column * size.width;
    const width = available - right;
    if (width >= minimum) return { row, right, width };
    // A compact bar can use the pane padding as well as the last blank cells.
    const gap = { row, right: inset, width: available - inset };
    if (gap.width >= minimum) return gap;
    if (gap.width >= best.width) best = gap;
  }
  // Keep the exit status beside the buttons when the full header won't fit.
  const compact = 22 * buttons + (block.exit ? 7 * `exit ${block.exit}`.length : 0);
  if (best.width >= compact) return { ...best, compact: true };
  // A dense block leaves only the gutter beside its last visible rows.
  const gutterRows = Math.min(buttons, last - block.firstRow + 1);
  const row = last + 1 - gutterRows;
  // When the pane controls cover the right gutter, use the left padding.
  if (reserved(row, gutterRows) > 0) {
    return { row, right: pane.right - grid.left, width: grid.left - pane.left, gutterRows };
  }
  return { row, right: 0, width: Math.min(22, gutter), gutterRows };
}

function sameBlock(a: BlockView | undefined, b: BlockView | undefined): boolean {
  if (!a || !b) return a === b;
  return (
    a.id === b.id &&
    a.firstRow === b.firstRow &&
    a.rows === b.rows &&
    a.exit === b.exit &&
    a.hasOutput === b.hasOutput &&
    a.fullOutput?.id === b.fullOutput?.id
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
