// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The editor's look, from the app's tokens only: light and dark follow the
// app theme with no second palette (ADR 0041). With everything it imports it
// makes the codemirror-core chunk (vite.config.ts), so it imports nothing the
// app loads at start: that would put CodeMirror in the startup download.

import { HighlightStyle } from "@codemirror/language";
import { EditorView } from "@codemirror/view";
import { tags as t } from "@lezer/highlight";

/**
 * Lezer highlight tags to the `--tm-syn-*` tokens. A grammar colours what it
 * has: Python, TypeScript and YAML tag different things, so they look
 * different. Each token reads at 4.5:1 on the pane (theme-contrast.test.ts).
 */
export const highlightStyle = HighlightStyle.define([
  {
    tag: [
      t.keyword,
      t.controlKeyword,
      t.definitionKeyword,
      t.moduleKeyword,
      t.operatorKeyword,
      t.modifier,
    ],
    color: "var(--tm-syn-kw)",
  },
  { tag: t.tagName, color: "var(--tm-syn-kw)" },
  {
    tag: [t.typeName, t.className, t.namespace, t.standard(t.typeName), t.attributeName],
    color: "var(--tm-syn-type)",
  },
  {
    tag: [
      t.function(t.variableName),
      t.function(t.definition(t.variableName)),
      t.function(t.propertyName),
      t.macroName,
    ],
    color: "var(--tm-syn-fn)",
  },
  {
    tag: [t.string, t.special(t.string), t.character, t.regexp, t.escape],
    color: "var(--tm-syn-str)",
  },
  { tag: [t.number, t.integer, t.float], color: "var(--tm-syn-num)" },
  { tag: t.comment, color: "var(--tm-syn-com)", fontStyle: "italic" },
  {
    tag: [t.bool, t.null, t.atom, t.self, t.constant(t.variableName), t.standard(t.variableName)],
    color: "var(--tm-syn-const)",
  },
  { tag: [t.propertyName, t.definition(t.propertyName)], color: "var(--tm-syn-prop)" },
  { tag: [t.meta, t.annotation, t.processingInstruction], color: "var(--tm-syn-dec)" },
  { tag: [t.operator, t.punctuation, t.separator], color: "var(--tm-syn-op)" },
  { tag: t.heading, color: "var(--tm-syn-head)", fontWeight: "600" },
  { tag: [t.special(t.variableName), t.labelName], color: "var(--tm-syn-var)" },
  { tag: t.emphasis, fontStyle: "italic" },
  { tag: t.strong, fontWeight: "600" },
  { tag: t.link, textDecoration: "underline" },
  { tag: t.invalid, color: "var(--tm-red)" },
]);

/** The view: the pane's surface, the mono face, and the app's selection and focus colours. */
export const editorTheme = EditorView.theme({
  "&": {
    height: "100%",
    color: "var(--tm-text)",
    backgroundColor: "var(--tm-pane)",
    fontSize: "var(--tm-fs-md)",
  },
  "&.cm-focused": { outline: "none" },
  // Ligatures off, as in the preview beside it: CodeMirror's text is not in
  // `pre` or `code`, so the app's rule for those does not reach it.
  ".cm-scroller": {
    fontFamily: "var(--tm-font-mono)",
    lineHeight: "1.6",
    fontFeatureSettings: "normal",
    fontVariantLigatures: "none",
  },
  ".cm-content": { caretColor: "var(--tm-text)", padding: "var(--tm-space-2) 0" },
  ".cm-cursor, .cm-dropCursor": { borderLeftColor: "var(--tm-text)" },
  "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection":
    { backgroundColor: "var(--tm-select)" },
  ".cm-gutters": {
    backgroundColor: "var(--tm-pane)",
    color: "var(--tm-dim)",
    border: "none",
  },
  ".cm-lineNumbers .cm-gutterElement": { padding: "0 var(--tm-space-1) 0 var(--tm-space-3)" },
  ".cm-activeLine": { backgroundColor: "var(--tm-hover)" },
  ".cm-activeLineGutter": { backgroundColor: "transparent", color: "var(--tm-text)" },
  ".cm-matchingBracket, &.cm-focused .cm-matchingBracket": {
    backgroundColor: "var(--tm-accent-soft)",
    outline: "1px solid var(--tm-line-strong)",
  },
  ".cm-searchMatch": { backgroundColor: "var(--tm-warn-bg)", outline: "1px solid var(--tm-amber)" },
  ".cm-searchMatch.cm-searchMatch-selected": { backgroundColor: "var(--tm-accent-soft)" },
  ".cm-selectionMatch": { backgroundColor: "var(--tm-accent-soft)" },
  ".cm-foldPlaceholder": {
    backgroundColor: "var(--tm-hover)",
    border: "1px solid var(--tm-line-strong)",
    color: "var(--tm-muted)",
  },
  ".cm-specialChar": { color: "var(--tm-red)" },
  ".cm-panels": {
    backgroundColor: "var(--tm-rail)",
    color: "var(--tm-text)",
    fontFamily: "var(--tm-font-ui)",
    fontSize: "var(--tm-fs-sm)",
  },
  ".cm-panels.cm-panels-top": { borderBottom: "1px solid var(--tm-line)" },
  ".cm-panels.cm-panels-bottom": { borderTop: "1px solid var(--tm-line)" },
  ".cm-textfield": {
    backgroundColor: "var(--tm-pane)",
    color: "var(--tm-text)",
    border: "1px solid var(--tm-line-strong)",
    borderRadius: "var(--tm-radius-sm)",
  },
  ".cm-button": {
    backgroundImage: "none",
    backgroundColor: "var(--tm-elev)",
    color: "var(--tm-text)",
    border: "1px solid var(--tm-line-strong)",
    borderRadius: "var(--tm-radius-sm)",
  },
});
