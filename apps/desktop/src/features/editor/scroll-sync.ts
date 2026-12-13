// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Split view keeps the Markdown source and its preview at the same place, as
// VS Code and JetBrains do. Each preview block carries the source line it
// starts on (`data-line`, from markdown-preview.ts); between two blocks the
// position is interpolated. The pane the user is in leads and the other
// follows, so a scroll the sync makes never echoes back.

// A type only: the view's methods come with the editor chunk.
import type { EditorView } from "@codemirror/view";

/** A preview block: the source line it starts on (from 1) and its top in the preview's scroll space. */
export interface Anchor {
  readonly line: number;
  readonly top: number;
}

/**
 * The anchors to map with: ordered by line, each lower than the last, with a
 * start at line 1, top 0 and an end after the last line, at the content's
 * height. A block nested out of order (a later line drawn higher) is
 * dropped. O(n log n).
 */
export function normalize(
  anchors: readonly Anchor[],
  lines: number,
  height: number,
): readonly Anchor[] {
  const sorted = anchors.toSorted((a, b) => a.line - b.line || a.top - b.top);
  const out: Anchor[] = [{ line: 1, top: 0 }];
  for (const anchor of sorted) {
    const last = out[out.length - 1]!;
    if (anchor.line <= last.line || anchor.top < last.top) continue;
    if (anchor.line > lines) break;
    out.push(anchor);
  }
  const last = out[out.length - 1]!;
  out.push({ line: lines + 1, top: Math.max(height, last.top) });
  return out;
}

/** The last index whose `key` is at most `value`, in a list ordered by it. O(log n). */
function floorIndex(anchors: readonly Anchor[], value: number, key: "line" | "top"): number {
  let lo = 0;
  let hi = anchors.length - 1;
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1;
    if (anchors[mid]![key] <= value) lo = mid;
    else hi = mid - 1;
  }
  return lo;
}

/**
 * The preview top for a source position: `line` is from 1 and may carry a
 * fraction, the share of that line already scrolled past. `anchors` come from
 * `normalize`. O(log n).
 */
export function topForLine(anchors: readonly Anchor[], line: number): number {
  if (anchors.length === 0) return 0;
  const i = floorIndex(anchors, line, "line");
  const a = anchors[i]!;
  const b = anchors[i + 1];
  if (!b) return a.top;
  const share = Math.min(1, Math.max(0, (line - a.line) / (b.line - a.line)));
  return a.top + share * (b.top - a.top);
}

/** The source position for a preview top, the inverse of `topForLine`. O(log n). */
export function lineForTop(anchors: readonly Anchor[], top: number): number {
  if (anchors.length === 0) return 1;
  // Several blocks may share a top: take the last of them, then step back
  // to the first, so the source shows the earliest line drawn there.
  let i = floorIndex(anchors, top, "top");
  while (i > 0 && anchors[i - 1]!.top === anchors[i]!.top) i--;
  const a = anchors[i]!;
  const b = anchors.slice(i + 1).find((next) => next.top > a.top);
  if (!b) return a.line;
  const share = Math.min(1, Math.max(0, (top - a.top) / (b.top - a.top)));
  return a.line + share * (b.line - a.line);
}

/** The source side: a CodeMirror view through `sourceScroll`, or a test's stand-in. */
export interface SourceScroll {
  /** The element that scrolls. */
  readonly scroller: HTMLElement;
  /** The document's line count. */
  lines(): number;
  /** The position at the top of the view: a line from 1, with the share of it scrolled past. */
  lineAtTop(): number;
  /** Scrolls so that position is at the top. */
  scrollToLine(line: number): void;
}

/**
 * The source side over a CodeMirror view: positions are lines from 1 with
 * the share of the line scrolled past, so a long wrapped line keeps the
 * preview moving through it. O(log lines) each.
 */
export function sourceScroll(view: EditorView): SourceScroll {
  const scroller = view.scrollDOM;
  return {
    scroller,
    lines: () => view.state.doc.lines,
    lineAtTop() {
      const height = Math.max(0, scroller.scrollTop - view.documentPadding.top);
      const block = view.lineBlockAtHeight(height);
      const line = view.state.doc.lineAt(block.from).number;
      const share = block.height > 0 ? (height - block.top) / block.height : 0;
      return line + Math.min(1, Math.max(0, share));
    },
    scrollToLine(position) {
      const doc = view.state.doc;
      const number = Math.min(doc.lines, Math.max(1, Math.floor(position)));
      const block = view.lineBlockAt(doc.line(number).from);
      const share = Math.min(1, Math.max(0, position - number));
      scroller.scrollTop = block.top + share * block.height + view.documentPadding.top;
    },
  };
}

/** Whether an element is scrolled to the end, within a pixel. */
function atEnd(element: HTMLElement): boolean {
  return (
    element.scrollTop > 0 && element.scrollTop + element.clientHeight >= element.scrollHeight - 1
  );
}

/** Each `[data-line]` block's line and top, in the preview's scroll space. O(n) layout reads. */
export function measure(preview: HTMLElement): Anchor[] {
  const origin = preview.getBoundingClientRect().top - preview.scrollTop;
  const anchors: Anchor[] = [];
  for (const element of preview.querySelectorAll<HTMLElement>("[data-line]")) {
    const line = Number(element.dataset["line"]);
    if (!Number.isFinite(line)) continue;
    anchors.push({ line, top: element.getBoundingClientRect().top - origin });
  }
  return anchors;
}

/**
 * Keeps `source` and `preview` at the same place while both show. The pane
 * the pointer, wheel, touch or focus is in leads; the other follows on the
 * next frame. Returns the unlink.
 */
export function linkScroll(source: SourceScroll, preview: HTMLElement): () => void {
  let lead: "source" | "preview" = "source";
  let frame = 0;
  let anchors: readonly Anchor[] | undefined;
  const map = () => (anchors ??= normalize(measure(preview), source.lines(), preview.scrollHeight));
  const visible = () => preview.offsetParent !== null && source.scroller.offsetParent !== null;

  const follow = () => {
    frame = 0;
    if (!visible()) return;
    if (lead === "source") {
      const from = source.scroller;
      let top: number;
      if (from.scrollTop <= 0) top = 0;
      else if (atEnd(from)) top = preview.scrollHeight;
      else top = topForLine(map(), source.lineAtTop());
      if (Math.abs(preview.scrollTop - top) >= 1) preview.scrollTop = top;
    } else {
      if (preview.scrollTop <= 0) source.scroller.scrollTop = 0;
      else if (atEnd(preview)) source.scroller.scrollTop = source.scroller.scrollHeight;
      else source.scrollToLine(lineForTop(map(), preview.scrollTop));
    }
  };
  const schedule = () => {
    if (frame === 0) frame = requestAnimationFrame(follow);
  };
  const onSource = () => {
    if (lead === "source") schedule();
  };
  const onPreview = () => {
    if (lead === "preview") schedule();
  };
  const leadSource = () => {
    lead = "source";
  };
  const leadPreview = () => {
    lead = "preview";
  };
  const events = ["pointerenter", "wheel", "touchstart", "focusin", "keydown"] as const;
  for (const name of events) {
    source.scroller.addEventListener(name, leadSource, { passive: true });
    preview.addEventListener(name, leadPreview, { passive: true });
  }
  source.scroller.addEventListener("scroll", onSource, { passive: true });
  preview.addEventListener("scroll", onPreview, { passive: true });
  // A new render or a new width moves the blocks: measure again, and let the
  // preview follow the text being typed.
  const remeasure = () => {
    anchors = undefined;
    if (lead === "source") schedule();
  };
  const mutations = new MutationObserver(remeasure);
  mutations.observe(preview, { childList: true, subtree: true });
  const resize = new ResizeObserver(remeasure);
  resize.observe(preview);
  resize.observe(source.scroller);
  return () => {
    cancelAnimationFrame(frame);
    mutations.disconnect();
    resize.disconnect();
    for (const name of events) {
      source.scroller.removeEventListener(name, leadSource);
      preview.removeEventListener(name, leadPreview);
    }
    source.scroller.removeEventListener("scroll", onSource);
    preview.removeEventListener("scroll", onPreview);
  };
}
