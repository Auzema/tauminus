// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { MergeView, unifiedMergeView, getChunks, getOriginalDoc } from "@codemirror/merge";
import { EditorState, Text } from "@codemirror/state";
import { EditorView, gutter, GutterMarker, lineNumbers } from "@codemirror/view";
import { language as activeLanguage, syntaxHighlighting } from "@codemirror/language";
import { highlightCode } from "@lezer/highlight";
import type { DiffNoteSideSpec } from "@/ipc/index.ts";
import type { GitDiffHunkView } from "@/ipc/git.ts";
import { languageOf } from "@/features/editor/languages.ts";
import { editorTheme, highlightStyle } from "@/features/editor/theme.ts";

export interface DiffNoteAnchor {
  readonly side: DiffNoteSideSpec;
  readonly startLine: number;
  readonly endLine: number;
  readonly quoted: string;
}

export interface DiffSelection extends DiffNoteAnchor {
  readonly context: string;
}

type AddNote = (anchor: DiffNoteAnchor, trigger: HTMLButtonElement) => void;

function cleanQuotedLine(text: string): string {
  return text.replaceAll("\r\n", "\n").replaceAll("\r", "");
}

function sameAnchor(a: DiffNoteAnchor, b: DiffNoteAnchor): boolean {
  return (
    a.side === b.side &&
    a.startLine === b.startLine &&
    a.endLine === b.endLine &&
    a.quoted === b.quoted
  );
}

function exposeNoteGutters(root: HTMLElement): void {
  for (const gutters of root.querySelectorAll<HTMLElement>(".cm-gutters")) {
    if (gutters.hasAttribute("aria-hidden")) gutters.removeAttribute("aria-hidden");
  }
  for (const decorative of root.querySelectorAll<HTMLElement>(
    ".cm-lineNumbers, .diff-coordinates",
  )) {
    if (decorative.getAttribute("aria-hidden") !== "true") {
      decorative.setAttribute("aria-hidden", "true");
    }
  }
}

function createNoteTrigger(anchor: DiffNoteAnchor, onAddNote: AddNote): HTMLButtonElement {
  const button = document.createElement("button");
  button.type = "button";
  button.className = "diff-note-trigger";
  button.textContent = "+";
  const label =
    anchor.side === "old"
      ? `Add note on old line ${String(anchor.startLine)}`
      : `Add note on line ${String(anchor.startLine)}`;
  button.setAttribute("aria-label", label);
  button.title = label;
  button.addEventListener("click", (event) => {
    event.preventDefault();
    event.stopPropagation();
    onAddNote(anchor, button);
  });
  return button;
}

class NoteMarker extends GutterMarker {
  readonly anchor: DiffNoteAnchor;
  readonly onAddNote: AddNote;
  constructor(anchor: DiffNoteAnchor, onAddNote: AddNote) {
    super();
    this.anchor = anchor;
    this.onAddNote = onAddNote;
  }
  override eq(other: NoteMarker) {
    return this.onAddNote === other.onAddNote && sameAnchor(this.anchor, other.anchor);
  }
  override toDOM() {
    return createNoteTrigger(this.anchor, this.onAddNote);
  }
}

class NoteGroupMarker extends GutterMarker {
  readonly anchors: readonly DiffNoteAnchor[];
  readonly onAddNote: AddNote;
  constructor(anchors: readonly DiffNoteAnchor[], onAddNote: AddNote) {
    super();
    this.anchors = anchors;
    this.onAddNote = onAddNote;
  }
  override eq(other: NoteGroupMarker) {
    return (
      this.onAddNote === other.onAddNote &&
      this.anchors.length === other.anchors.length &&
      this.anchors.every((anchor, i) => {
        const peer = other.anchors[i];
        return peer !== undefined && sameAnchor(anchor, peer);
      })
    );
  }
  override toDOM() {
    const group = document.createElement("span");
    group.className = "diff-note-trigger-group";
    for (const anchor of this.anchors) {
      group.append(createNoteTrigger(anchor, this.onAddNote));
    }
    return group;
  }
}

class Coordinates extends GutterMarker {
  readonly text: string;
  constructor(text: string) {
    super();
    this.text = text;
  }
  override eq(other: Coordinates) {
    return this.text === other.text;
  }
  override toDOM() {
    const node = document.createElement("span");
    node.textContent = this.text;
    return node;
  }
}

function appendDiffRecord(
  parent: HTMLElement,
  line: GitDiffHunkView["lines"][number],
  coordinates: string,
  tokens: DocumentFragment | undefined,
  noteTrigger?: HTMLButtonElement,
) {
  const row = document.createElement("div");
  row.className = "diff-record " + line.kind;
  const number = document.createElement("span");
  number.className = "diff-coordinate";
  number.textContent = coordinates;
  const sign = document.createElement("span");
  sign.textContent = line.kind === "addition" ? "+" : line.kind === "deletion" ? "\u2212" : " ";
  const code = document.createElement("code");
  code.append(tokens ?? line.text);
  if (noteTrigger) row.append(noteTrigger, number, sign, code);
  else row.append(number, sign, code);
  parent.append(row);
  if (line.noNewline) {
    const note = document.createElement("small");
    note.textContent = "No newline at end of file";
    parent.append(note);
  }
}

// Only the displayed hunks are available. Start a new comparison at each
// hunk, so the omitted ranges never become invented context or line numbers.
export async function mountDiff(
  parent: HTMLElement,
  hunks: GitDiffHunkView[],
  path: string,
  wide: boolean,
  signal: AbortSignal,
  options?: {
    readonly onAddNote?: AddNote | undefined;
    readonly onSelectRange?: ((anchor: DiffSelection | null) => void) | undefined;
  },
) {
  const { languageExtension } = await import("@/features/editor/codemirror.ts");
  const language = await languageExtension(languageOf(path).id);
  if (signal.aborted) return;
  const base = [
    language,
    syntaxHighlighting(highlightStyle),
    editorTheme,
    EditorState.readOnly.of(true),
    EditorView.editable.of(false),
    // Unfocused, non-tabbable read-only editors synchronize a native range
    // anchored inside them back to their own (hunk-local) selection.
    EditorView.contentAttributes.of({ tabindex: "0" }),
  ];
  if (highlightStyle.module) {
    const style = document.createElement("style");
    style.textContent = highlightStyle.module.getRules();
    parent.append(style);
  }
  const documents = new Map<Element, GitDiffHunkView>();
  const tab = parent.closest<HTMLElement>(".git-diff-tab")!;
  const mounted = new Map<Element, { destroy(): void }>();
  const nearby = new Set<Element>();

  function records(hunk: GitDiffHunkView) {
    return wide
      ? [
          ...hunk.lines.filter((l) => l.oldLine !== null),
          ...hunk.lines.filter((l) => l.newLine !== null),
        ]
      : hunk.lines;
  }

  function endpoint(node: Node, offset: number) {
    const element = node instanceof HTMLElement ? node : node.parentElement;
    const section = element?.closest(".git-diff-body > section");
    const body = section?.lastElementChild;
    const hunk = body && documents.get(body);
    if (!element || !hunk || !body) return undefined;
    if (element.closest("header")) return { hunk, row: -1, column: offset };
    const pane = element.closest(".diff-placeholder pre");
    if (pane) {
      const prefix = document.createRange();
      prefix.selectNodeContents(pane);
      prefix.setEnd(node, offset);
      const lines = prefix.toString().split("\n");
      return {
        hunk,
        row: lines.length - 1 + (pane.previousElementSibling ? hunk.oldCount : 0),
        column: lines[lines.length - 1]!.length,
      };
    }
    const note = element.closest("small");
    if (note) {
      // A marker beside an exact Git record belongs to that side. The shared
      // marker below a merge view follows the final context line of the hunk.
      const adjacent = note.previousElementSibling?.matches(".diff-record")
        ? note.previousElementSibling.querySelector("code")
        : null;
      const rows = records(hunk);
      const row = adjacent
        ? Array.from(body.querySelectorAll("code")).indexOf(adjacent)
        : rows.length - 1;
      const source = rows[row];
      return source && { hunk, row, column: source.text.length };
    }
    const code = element.closest(".diff-record")?.querySelector("code");
    const deleted = element.closest<HTMLElement>(".cm-deletedChunk > .cm-deletedLine");
    const editorRoot = element.closest<HTMLElement>(".cm-editor");
    const editor = editorRoot && EditorView.findFromDOM(editorRoot);
    let row: number, column: number;
    if (code || deleted) {
      const line = code ?? deleted!;
      const prefix = document.createRange();
      prefix.selectNodeContents(line);
      prefix.setEnd(node, offset);
      // A boundary in the row's number or sign precedes the first source character.
      column = prefix.toString().length;
      if (code) row = Array.from(body.querySelectorAll("code")).indexOf(code);
      else {
        const widget = line.parentElement!;
        const chunk =
          editor &&
          getChunks(editor.state)?.chunks.find((c) => c.fromB === editor.posAtDOM(widget));
        if (!editor || !chunk) return undefined;
        const index =
          getOriginalDoc(editor.state).lineAt(chunk.fromA).number -
          1 +
          Array.from(widget.children).indexOf(line);
        row = hunk.lines.findIndex((l) => l.oldLine === hunk.oldStart + index);
      }
    } else if (editor && element.closest(".cm-line")) {
      const pos = editor.posAtDOM(node, offset);
      const line = editor.state.doc.lineAt(pos);
      column = pos - line.from;
      const before = editor.dom.classList.contains("cm-merge-a");
      row = wide
        ? line.number - 1 + (before ? 0 : hunk.oldCount)
        : hunk.lines.findIndex((l) => l.newLine === hunk.newStart + line.number - 1);
    } else return undefined;
    return row < 0 ? undefined : { hunk, row, column };
  }

  // CodeMirror also virtualizes lines inside a single large hunk. The source
  // records, including unified deletions, are authoritative between endpoints.
  function selectedCode(range: Range) {
    if (!hunks.length || !range.intersectsNode(parent)) return undefined;
    const from =
      range.comparePoint(parent, 0) === 0
        ? { hunk: hunks[0]!, row: -1, column: 0 }
        : endpoint(range.startContainer, range.startOffset);
    const lastHunk = hunks[hunks.length - 1]!;
    const to =
      range.comparePoint(parent, parent.childNodes.length) === 0
        ? { hunk: lastHunk, row: records(lastHunk).length - 1, column: Infinity }
        : endpoint(range.endContainer, range.endOffset);
    if (!from || !to) return undefined;
    const result: string[] = [];
    // The heading fields and file metadata precede the virtualized patch.
    // Clip each field to the native range so a partial filename stays partial.
    for (const field of tab.querySelectorAll(
      ":scope > header > *:not([data-diff-notes-controls]), :scope > pre",
    )) {
      if (!range.intersectsNode(field)) continue;
      const part = document.createRange();
      part.selectNodeContents(field);
      if (part.compareBoundaryPoints(Range.START_TO_START, range) < 0)
        part.setStart(range.startContainer, range.startOffset);
      if (part.compareBoundaryPoints(Range.END_TO_END, range) > 0)
        part.setEnd(range.endContainer, range.endOffset);
      if (!part.collapsed) result.push(part.toString());
    }
    for (const hunk of hunks.slice(hunks.indexOf(from.hunk), hunks.indexOf(to.hunk) + 1)) {
      const rows = records(hunk);
      const first = hunk === from.hunk ? from.row : -1;
      const last = hunk === to.hunk ? to.row : rows.length - 1;
      for (let i = first; i <= last; i++) {
        const text = i === -1 ? hunk.header : rows[i]?.text;
        if (text !== undefined)
          result.push(
            text.slice(
              hunk === from.hunk && i === first ? from.column : 0,
              hunk === to.hunk && i === last ? to.column : undefined,
            ),
          );
      }
    }
    return result.join("\n");
  }

  // A scrollbar jump can skip whole hunks. Keep their source in the native
  // selection with one lightweight text node per pane between live editors.
  function placeholder(body: HTMLElement, hunk: GitDiffHunkView) {
    const plain = document.createElement("div");
    plain.className = wide ? "diff-placeholder split" : "diff-placeholder";
    const panes = wide
      ? [hunk.lines.filter((l) => l.oldLine !== null), hunk.lines.filter((l) => l.newLine !== null)]
      : [hunk.lines];
    for (const lines of panes) {
      const pane = document.createElement("pre");
      pane.textContent = lines.map((line) => line.text).join("\n");
      plain.append(pane);
    }
    body.append(plain);
  }

  function updateBody(body: HTMLElement) {
    const selection = document.getSelection();
    // Even a collapsed anchor may be the start of an in-progress drag.
    if (body.contains(selection?.anchorNode ?? null) || body.contains(selection?.focusNode ?? null))
      return;
    const hunk = documents.get(body);
    if (!hunk) return;
    if (nearby.has(body) && !mounted.has(body)) {
      body.replaceChildren();
      mounted.set(body, mountHunk(body, hunk));
    } else if (!nearby.has(body) && mounted.has(body)) {
      body.style.minHeight = body.offsetHeight + "px";
      mounted.get(body)?.destroy();
      mounted.delete(body);
      placeholder(body, hunk);
    }
  }

  // Use native cross-editor selection instead of CodeMirror's per-editor drag.
  parent.addEventListener(
    "mousedown",
    (e) => {
      if (e.button === 0) e.stopPropagation();
    },
    { capture: true, signal },
  );
  document.addEventListener(
    "copy",
    (e) => {
      const selection = document.getSelection();
      if (
        !selection ||
        selection.isCollapsed ||
        !tab.contains(selection.anchorNode) ||
        !tab.contains(selection.focusNode)
      )
        return;
      const text = selectedCode(selection.getRangeAt(0));
      if (text === undefined || !e.clipboardData) return;
      // A focused CodeMirror instance otherwise writes only its local selection.
      e.stopPropagation();
      e.clipboardData.setData("text/plain", text);
      e.preventDefault();
    },
    { capture: true, signal },
  );
  function selectedNoteRange(range: Range): DiffSelection | null {
    if (!hunks.length || !range.intersectsNode(parent)) return null;
    const from = endpoint(range.startContainer, range.startOffset);
    const rawTo = endpoint(range.endContainer, range.endOffset);
    if (!from || !rawTo || from.row < 0 || rawTo.row < 0) return null;
    const adjustedToRow =
      rawTo.column === 0 && rawTo.row > 0 && (rawTo.hunk !== from.hunk || rawTo.row > from.row)
        ? rawTo.row - 1
        : rawTo.row;
    const fromHunkIndex = hunks.indexOf(from.hunk);
    const toHunkIndex = hunks.indexOf(rawTo.hunk);
    if (fromHunkIndex < 0 || toHunkIndex < fromHunkIndex) return null;
    const collected: GitDiffHunkView["lines"][number][] = [];
    let side: DiffNoteSideSpec = "new";
    if (wide) {
      const fromOldCount = from.hunk.lines.filter((l) => l.oldLine !== null).length;
      side = from.row < fromOldCount ? "old" : "new";
      for (const hunk of hunks.slice(fromHunkIndex, toHunkIndex + 1)) {
        const rows = records(hunk);
        const oldCount = hunk.lines.filter((l) => l.oldLine !== null).length;
        const first = hunk === from.hunk ? from.row : side === "old" ? 0 : oldCount;
        const last =
          hunk === rawTo.hunk ? adjustedToRow : side === "old" ? oldCount - 1 : rows.length - 1;
        for (let i = first; i <= last; i++) {
          const line = rows[i];
          if (!line) continue;
          if ((side === "old" && i < oldCount) || (side === "new" && i >= oldCount)) {
            collected.push(line);
          }
        }
      }
    } else {
      for (const hunk of hunks.slice(fromHunkIndex, toHunkIndex + 1)) {
        const rows = records(hunk);
        const first = hunk === from.hunk ? from.row : 0;
        const last = hunk === rawTo.hunk ? adjustedToRow : rows.length - 1;
        for (let i = first; i <= last; i++) {
          const line = rows[i];
          if (line) collected.push(line);
        }
      }
      side = collected.every((line) => line.newLine === null) ? "old" : "new";
    }
    const linesOnSide = collected
      .map((line) => (side === "old" ? line.oldLine : line.newLine))
      .filter((num): num is number => num !== null);
    if (linesOnSide.length === 0) return null;
    return {
      side,
      startLine: Math.min(...linesOnSide),
      endLine: Math.max(...linesOnSide),
      quoted: collected.map((line) => cleanQuotedLine(line.text)).join("\n"),
      context: [
        path,
        ...collected.map((line) => {
          const old = side === "old" || line.newLine === null;
          const number = old ? line.oldLine : line.newLine;
          return `> ${old ? "old " : ""}L${String(number)}: ${cleanQuotedLine(line.text)}`;
        }),
      ].join("\n"),
    };
  }

  document.addEventListener(
    "selectionchange",
    () => {
      for (const body of mounted.keys())
        if (body instanceof HTMLElement && !nearby.has(body)) updateBody(body);
      for (const body of nearby)
        if (body instanceof HTMLElement && !mounted.has(body)) updateBody(body);
      if (options?.onSelectRange) {
        const selection = document.getSelection();
        if (
          selection &&
          !selection.isCollapsed &&
          selection.anchorNode &&
          selection.focusNode &&
          parent.contains(selection.anchorNode) &&
          parent.contains(selection.focusNode)
        ) {
          options.onSelectRange(selectedNoteRange(selection.getRangeAt(0)));
        } else if (!document.activeElement?.closest("[data-diff-notes-controls]")) {
          options.onSelectRange(null);
        }
      }
    },
    { signal },
  );
  function pinSelectionEndpoints() {
    const selection = document.getSelection();
    if (
      !selection?.anchorNode ||
      !selection.focusNode ||
      !tab.contains(selection.anchorNode) ||
      !tab.contains(selection.focusNode)
    )
      return;
    const { anchorNode, anchorOffset, focusNode, focusOffset } = selection;
    // CodeMirror retains the lines at both ends of its own selection while
    // scrolling. A browser selection can span two editors or two rows in one.
    const pinned = new Map<EditorView, { anchor: number; head: number }>();
    for (const [node, offset] of [
      [selection.anchorNode, selection.anchorOffset],
      [selection.focusNode, selection.focusOffset],
    ] as const) {
      if (!node || !parent.contains(node)) continue;
      const element = node instanceof HTMLElement ? node : node.parentElement;
      const root = element?.closest<HTMLElement>(".cm-editor");
      const editor = root && EditorView.findFromDOM(root);
      if (!editor || !editor.contentDOM.contains(node)) continue;
      const widget = element?.closest(".cm-deletedChunk");
      const pos = widget ? editor.posAtDOM(widget) : editor.posAtDOM(node, offset);
      const existing = pinned.get(editor);
      if (existing) existing.head = pos;
      else pinned.set(editor, { anchor: pos, head: pos });
    }
    for (const [editor, range] of pinned) {
      // A focused contentDOM writes its local selection back to the document
      // on dispatch and redraw. Let its scroller own focus for native ranges
      // that include another editor, a heading or a deletion widget.
      if (
        editor.hasFocus &&
        (!editor.contentDOM.contains(anchorNode) ||
          !editor.contentDOM.contains(focusNode) ||
          anchorNode.parentElement?.closest(".cm-deletedChunk") ||
          focusNode.parentElement?.closest(".cm-deletedChunk"))
      ) {
        editor.scrollDOM.focus({ preventScroll: true });
        if (
          selection.anchorNode !== anchorNode ||
          selection.anchorOffset !== anchorOffset ||
          selection.focusNode !== focusNode ||
          selection.focusOffset !== focusOffset
        )
          selection.setBaseAndExtent(anchorNode, anchorOffset, focusNode, focusOffset);
      }
      const { anchor, head } = editor.state.selection.main;
      if (anchor !== range.anchor || head !== range.head) editor.dispatch({ selection: range });
    }
  }
  document.addEventListener("selectionchange", pinSelectionEndpoints, { signal });
  tab.addEventListener("scroll", pinSelectionEndpoints, { signal });
  const observer = new IntersectionObserver(
    (entries) => {
      for (const { target, isIntersecting } of entries) {
        if (!(target instanceof HTMLElement)) continue;
        if (isIntersecting) nearby.add(target);
        else nearby.delete(target);
        updateBody(target);
      }
    },
    { root: tab, rootMargin: "320px 0px" },
  );
  signal.addEventListener(
    "abort",
    () => {
      observer.disconnect();
      for (const view of mounted.values()) view.destroy();
    },
    { once: true },
  );
  for (const hunk of hunks) {
    const section = document.createElement("section");
    const heading = document.createElement("header");
    heading.textContent = hunk.header;
    const body = document.createElement("div");
    body.style.minHeight =
      (wide ? Math.max(hunk.oldCount, hunk.newCount) : hunk.lines.length) * 20 + 8 + "px";
    placeholder(body, hunk);
    section.append(heading, body);
    parent.append(section);
    documents.set(body, hunk);
    observer.observe(body);
  }

  function highlightLines(doc: Text): DocumentFragment[] {
    const parser = EditorState.create({ extensions: language }).facet(activeLanguage)?.parser;
    if (!parser) return [];
    const source = doc.toString();
    let row = document.createDocumentFragment();
    const rows = [row];
    highlightCode(
      source,
      parser.parse(source),
      highlightStyle,
      (text, classes) => {
        if (classes) {
          const token = document.createElement("span");
          token.className = classes;
          token.textContent = text;
          row.append(token);
        } else {
          row.append(text);
        }
      },
      () => {
        row = document.createDocumentFragment();
        rows.push(row);
      },
    );
    return rows;
  }

  function mountHunk(section: HTMLElement, hunk: GitDiffHunkView) {
    section.style.minHeight = "";
    const old = hunk.lines.filter((l) => l.oldLine !== null);
    const next = hunk.lines.filter((l) => l.newLine !== null);
    const doc = (lines: typeof old) =>
      Text.of(lines.length ? lines.map((line) => line.text) : [""]);
    const original = doc(old);
    const modified = doc(next);
    const onAddNote = options?.onAddNote;
    // CodeMirror represents both an empty document and a single empty line
    // as "". It also cannot distinguish two equal line bodies whose only
    // change is a final newline once joined. Render those Git records directly.
    if (
      hunk.lines.some((line) => line.kind !== "context" && line.noNewline) ||
      (original.eq(modified) && hunk.lines.some((line) => line.kind !== "context"))
    ) {
      const grid = document.createElement("div");
      grid.className = wide ? "diff-exact split" : "diff-exact";
      const beforeTokens = highlightLines(original);
      const afterTokens = highlightLines(modified);
      if (wide) {
        const before = document.createElement("div"),
          after = document.createElement("div");
        for (const [i, line] of old.entries())
          appendDiffRecord(
            before,
            line,
            String(line.oldLine),
            beforeTokens[i],
            onAddNote && line.oldLine !== null
              ? createNoteTrigger(
                  {
                    side: "old",
                    startLine: line.oldLine,
                    endLine: line.oldLine,
                    quoted: cleanQuotedLine(line.text),
                  },
                  onAddNote,
                )
              : undefined,
          );
        for (const [i, line] of next.entries())
          appendDiffRecord(
            after,
            line,
            String(line.newLine),
            afterTokens[i],
            onAddNote && line.newLine !== null
              ? createNoteTrigger(
                  {
                    side: "new",
                    startLine: line.newLine,
                    endLine: line.newLine,
                    quoted: cleanQuotedLine(line.text),
                  },
                  onAddNote,
                )
              : undefined,
          );
        grid.append(before, after);
      } else {
        for (const line of hunk.lines)
          appendDiffRecord(
            grid,
            line,
            String(line.oldLine ?? "") + "\t" + String(line.newLine ?? ""),
            line.newLine === null
              ? beforeTokens[line.oldLine! - hunk.oldStart]
              : afterTokens[line.newLine - hunk.newStart],
            onAddNote
              ? createNoteTrigger(
                  line.newLine !== null
                    ? {
                        side: "new",
                        startLine: line.newLine,
                        endLine: line.newLine,
                        quoted: cleanQuotedLine(line.text),
                      }
                    : {
                        side: "old",
                        startLine: line.oldLine!,
                        endLine: line.oldLine!,
                        quoted: cleanQuotedLine(line.text),
                      },
                  onAddNote,
                )
              : undefined,
          );
      }
      section.append(grid);
      return { destroy: () => grid.remove() };
    }
    const numbers = (lines: typeof old, side: "oldLine" | "newLine") =>
      lineNumbers({ formatNumber: (n) => String(lines[n - 1]?.[side] ?? "") });
    const sideNoteGutter = (lines: typeof old, side: DiffNoteSideSpec) =>
      onAddNote
        ? [
            EditorView.updateListener.of((update) => exposeNoteGutters(update.view.dom)),
            gutter({
              class: "diff-note-gutter",
              lineMarker(view, line) {
                const number = view.state.doc.lineAt(line.from).number;
                const source = lines[number - 1];
                const lineNumber = side === "old" ? source?.oldLine : source?.newLine;
                return source && lineNumber !== null && lineNumber !== undefined
                  ? new NoteMarker(
                      {
                        side,
                        startLine: lineNumber,
                        endLine: lineNumber,
                        quoted: cleanQuotedLine(source.text),
                      },
                      onAddNote,
                    )
                  : null;
              },
            }),
          ]
        : [];
    const comparison = wide
      ? new MergeView({
          parent: section,
          a: {
            doc: original,
            extensions: [base, ...sideNoteGutter(old, "old"), numbers(old, "oldLine")],
          },
          b: {
            doc: modified,
            extensions: [base, ...sideNoteGutter(next, "new"), numbers(next, "newLine")],
          },
          gutter: true,
        })
      : new EditorView({
          parent: section,
          doc: modified,
          extensions: [
            base,
            ...(onAddNote
              ? [
                  EditorView.updateListener.of((update) => exposeNoteGutters(update.view.dom)),
                  gutter({
                    class: "diff-note-gutter",
                    lineMarker(view, line) {
                      const number = view.state.doc.lineAt(line.from).number;
                      const source = next[number - 1];
                      return source && source.newLine !== null
                        ? new NoteMarker(
                            {
                              side: "new",
                              startLine: source.newLine,
                              endLine: source.newLine,
                              quoted: cleanQuotedLine(source.text),
                            },
                            onAddNote,
                          )
                        : null;
                    },
                    widgetMarker(view, _widget, block) {
                      const change = getChunks(view.state)?.chunks.find(
                        (c) => c.fromB === block.from,
                      );
                      if (!change || change.fromA === change.toA) return null;
                      const first =
                        original.lineAt(Math.min(change.fromA, original.length)).number - 1;
                      const last = original.lineAt(Math.min(change.endA, original.length)).number;
                      const anchors = old
                        .slice(first, last)
                        .filter((l): l is typeof l & { oldLine: number } => l.oldLine !== null)
                        .map((l) => ({
                          side: "old" as const,
                          startLine: l.oldLine,
                          endLine: l.oldLine,
                          quoted: cleanQuotedLine(l.text),
                        }));
                      return anchors.length > 0 ? new NoteGroupMarker(anchors, onAddNote) : null;
                    },
                  }),
                ]
              : []),
            gutter({
              class: "diff-coordinates",
              lineMarker(view, line) {
                const number = view.state.doc.lineAt(line.from).number;
                const source = next[number - 1];
                return source
                  ? new Coordinates(String(source.oldLine ?? "") + "\t" + source.newLine)
                  : null;
              },
              widgetMarker(view, _widget, block) {
                const change = getChunks(view.state)?.chunks.find((c) => c.fromB === block.from);
                if (!change) return null;
                if (change.fromA === change.toA) return null;
                const first = original.lineAt(Math.min(change.fromA, original.length)).number - 1;
                const last = original.lineAt(Math.min(change.endA, original.length)).number;
                return new Coordinates(
                  old
                    .slice(first, last)
                    .map((l) => String(l.oldLine) + "\t")
                    .join("\n"),
                );
              },
            }),
            unifiedMergeView({
              original,
              mergeControls: false,
              allowInlineDiffs: false,
              deletedChunkMaxLines: Number.MAX_SAFE_INTEGER,
            }),
          ],
        });
    if (onAddNote) exposeNoteGutters(section);
    const note = document.createElement("small");
    if (hunk.lines.some((line) => line.noNewline)) {
      note.textContent = "No newline at end of file";
      section.append(note);
    }
    return {
      destroy() {
        comparison.destroy();
        note.remove();
      },
    };
  }
}
