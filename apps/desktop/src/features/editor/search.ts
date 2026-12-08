// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Compartment, type Extension } from "@codemirror/state";
import type * as SearchModule from "@codemirror/search";
import {
  type EditorView,
  ViewPlugin,
  type ViewUpdate,
  keymap,
  logException,
} from "@codemirror/view";

type Search = typeof SearchModule;
type Open = "openSearchPanel" | "findNext" | "findPrevious" | "gotoLine";
type Select = "selectNextOccurrence" | "selectSelectionMatches";

/** Search is needed when the editor first has a selection or receives a search command. */
export function documentSearch(
  load: () => Promise<Search> = () => import("@codemirror/search"),
): Extension {
  const slot = new Compartment();
  let loaded: Search | undefined;
  let promise: Promise<Search> | undefined;
  let passiveLoadFailed = false;

  function extensions(module: Search) {
    return [
      module.highlightSelectionMatches(),
      module.search({ top: true }),
      keymap.of(module.searchKeymap),
    ];
  }

  const plugin = ViewPlugin.fromClass(
    class {
      alive = true;
      loading = false;
      failure: HTMLElement | undefined;
      input: HTMLInputElement | undefined;
      command: Open | undefined;
      selections: Select[] = [];
      submit: "next" | "previous" | undefined;
      readonly view: EditorView;
      readonly listeners = new AbortController();

      constructor(view: EditorView) {
        this.view = view;
        this.selection();
      }
      update(update: ViewUpdate) {
        if (
          update.selectionSet ||
          update.docChanged ||
          (update.focusChanged && !this.view.hasFocus)
        )
          this.selections.length = 0;
        if (update.selectionSet || update.docChanged) this.selection();
      }
      selection() {
        const { ranges, main } = this.view.state.selection;
        if (!passiveLoadFailed && ranges.length === 1 && !main.empty && main.to - main.from <= 200)
          this.start();
      }
      start() {
        if (this.loading) return;
        this.loading = true;
        const attempt = (promise ??= load());
        void attempt
          .then(
            (module) => {
              loaded = module;
              passiveLoadFailed = false;
              if (!this.alive) return;
              const { view, command, input, submit, selections } = this;
              const selected = view.hasFocus ? selections.slice() : [];
              const focused = input && view.root.activeElement === input;
              const value = input?.value;
              const start = input?.selectionStart;
              const end = input?.selectionEnd;
              // Reconfiguring removes the temporary field that owns keyboard focus.
              if (focused) view.focus();
              view.dispatch({ effects: slot.reconfigure(extensions(module)) });
              for (const select of selected) module[select](view);
              if (!command || (input && !focused)) return;
              module[command](view);
              if (!input || value === undefined) return;
              const field = view.dom.querySelector<HTMLInputElement>(
                command === "gotoLine" ? 'input[name="line"]' : 'input[name="search"]',
              );
              if (!field) return;
              field.value = value;
              field.setSelectionRange(start ?? value.length, end ?? value.length);
              field.dispatchEvent(new Event("change", { bubbles: true }));
              if (submit && command === "gotoLine") field.form?.requestSubmit();
              else if (submit) module[submit === "next" ? "findNext" : "findPrevious"](view);
            },
            (error: unknown) => {
              if (promise === attempt) {
                promise = undefined;
                passiveLoadFailed = true;
              }
              if (!this.alive) return;
              this.loading = false;
              const requested = this.input
                ? this.view.root.activeElement === this.input
                : this.view.hasFocus && this.selections.length > 0;
              this.cancel();
              if (requested) {
                const message = (this.failure ??= this.view.dom.ownerDocument.createElement("div"));
                message.className = "cm-panel";
                message.setAttribute("role", "alert");
                message.textContent = this.view.state.phrase(
                  "Search could not load. Open Find to try again.",
                );
                this.view.dom.prepend(message);
              }
              logException(this.view.state, error, "Loading editor search");
            },
          )
          .catch((error: unknown) =>
            logException(this.view.state, error, "Applying editor search"),
          );
      }
      run(command: Open | Select) {
        if (loaded) {
          const { view } = this;
          view.dispatch({ effects: slot.reconfigure(extensions(loaded)) });
          return loaded[command](view);
        }
        if (
          command === "selectSelectionMatches" &&
          (this.view.state.selection.main.empty || this.view.state.selection.ranges.length > 1)
        )
          return false;
        this.failure?.remove();
        if (command === "selectNextOccurrence" || command === "selectSelectionMatches") {
          this.selections.push(command);
        } else {
          this.command = command;
          // Own the first keystrokes synchronously, even on a slow asset read.
          const { view } = this;
          const field = (this.input ??= view.dom.ownerDocument.createElement("input"));
          field.className = "cm-textfield";
          const line = command === "gotoLine";
          field.setAttribute("aria-label", view.state.phrase(line ? "Go to line" : "Find"));
          const selection = view.state.selection.main;
          field.value = line
            ? String(view.state.doc.lineAt(selection.head).number)
            : selection.to - selection.from <= 100
              ? view.state.sliceDoc(selection.from, selection.to).replace(/\n/gu, "\\n")
              : "";
          view.dom.prepend(field);
          field.focus();
          field.select();
          field.addEventListener(
            "keydown",
            (event) => {
              if (event.key === "Escape") {
                event.preventDefault();
                this.cancel();
              } else if (event.key === "Enter" && !event.isComposing) {
                event.preventDefault();
                this.submit = event.shiftKey ? "previous" : "next";
              }
            },
            { signal: this.listeners.signal },
          );
        }
        this.start();
        return true;
      }
      cancel() {
        const focused = this.view.root.activeElement === this.input;
        this.input?.remove();
        this.input = undefined;
        this.command = undefined;
        this.selections.length = 0;
        this.submit = undefined;
        if (focused) this.view.focus();
      }
      destroy() {
        this.alive = false;
        this.listeners.abort();
        this.failure?.remove();
        this.input?.remove();
      }
    },
  );
  const run = (command: Open | Select) => (view: EditorView) =>
    view.plugin(plugin)?.run(command) ?? false;
  return slot.of([
    plugin,
    keymap.of([
      { key: "Mod-f", run: run("openSearchPanel") },
      { key: "F3", run: run("findNext"), shift: run("findPrevious"), preventDefault: true },
      { key: "Mod-g", run: run("findNext"), shift: run("findPrevious"), preventDefault: true },
      { key: "Mod-Shift-l", run: run("selectSelectionMatches") },
      { key: "Mod-Alt-g", run: run("gotoLine") },
      { key: "Mod-d", run: run("selectNextOccurrence"), preventDefault: true },
    ]),
  ]);
}
