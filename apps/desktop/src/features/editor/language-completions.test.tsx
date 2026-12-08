// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { CompletionContext, type CompletionSource } from "@codemirror/autocomplete";
import { LanguageSupport } from "@codemirror/language";
import { EditorState } from "@codemirror/state";
import { expect, test } from "vitest";
import { languageExtension } from "./codemirror";
import type { LanguageId } from "./languages";

// Each registered source can load on demand. Assert its option set through
// the editor's language-data facet, including both ordered JavaScript providers.
test.each([
  ["markdown", "<di", [["<article", "<div", "<section"]]],
  ["html", "<div tit", [["class", "id", "title"]]],
  ["css", ".sample { co", [["color", "display"]]],
  ["javascript", "function f(localName){ loc", [["function", "const"], ["localName"]]],
  ["typescript", "class Box impl", [["implements"], ["Box"]]],
] satisfies [LanguageId, string, string[][]][])(
  "%s supplies completions at the cursor",
  async (language, doc, expected) => {
    const extension = await languageExtension(language);
    expect(extension).toBeInstanceOf(LanguageSupport);
    const state = EditorState.create({ doc, extensions: extension });
    const pos = doc.length;
    const context = new CompletionContext(state, pos, true);
    const sources = state.languageDataAt<CompletionSource>("autocomplete", pos);
    const options = await Promise.all(
      sources.map(
        async (source) => (await source(context))?.options.map((option) => option.label) ?? [],
      ),
    );
    expect(options).toHaveLength(expected.length);
    for (const [index, labels] of expected.entries())
      expect(options[index]).toEqual(expect.arrayContaining(labels));
  },
);
