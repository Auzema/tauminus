// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The open documents, outside React (ADR 0041). Each project has at most one,
// shown over its work area. The text, its undo history and the view live in
// CodeMirror objects this store keeps privately; the snapshot React reads
// holds the file's identity, the dirty flag and the save state, never text.

// Type imports only: CodeMirror itself arrives with the editor chunk.
import type { EditorState, StateEffect, Text } from "@codemirror/state";
import type { EditorView } from "@codemirror/view";

import type { InspectorClient, InspectorReadScope } from "@/ipc/inspector.ts";
import type { LineEndingSpec, MetadataReasonSpec } from "@/ipc/project-files.ts";

// The editor chunk's shape; its code arrives with `import()` below.
import type * as Chunk from "./codemirror.ts";
import { type Indent, type Language, PLAIN, detectIndent, languageOf } from "./languages.ts";

type Editor = typeof Chunk;

/** What the editor reads and saves with: the Inspector's scoped commands. */
export type EditorFiles = Pick<InspectorClient, "read" | "readRange" | "write">;

/** A file to open over a project's work area. */
export interface OpenRequest {
  readonly projectId: string;
  readonly projectName: string;
  /** Where the project lives: "This computer" or the saved host's name. */
  readonly host: string;
  /** The scope the Inspector reads in; a save is refused once it changed. */
  readonly scope: InspectorReadScope;
  readonly files: EditorFiles;
  readonly path: string;
}

export type DocBody =
  | { readonly kind: "loading" }
  | {
      readonly kind: "text";
      /** Why the text cannot be edited; absent when it can. */
      readonly readOnly?: string;
      readonly indent: Indent;
      /** Absent for a large file shown in part, whose bytes are not decoded by the backend. */
      readonly encoding?: string;
      readonly bom: boolean;
      readonly lineEnding?: LineEndingSpec;
      readonly mixed: boolean;
    }
  /** Nothing to show as text: a binary or private key file, or a read that failed. */
  | { readonly kind: "none"; readonly reason: string };

/** One open document as React sees it. */
export interface EditorDoc {
  readonly projectId: string;
  readonly projectName: string;
  readonly host: string;
  readonly path: string;
  readonly language: Language;
  readonly body: DocBody;
  /** The text differs from what was opened or last saved. */
  readonly dirty: boolean;
  readonly saving: boolean;
  /** When the host last confirmed a save of this document, in ms since the epoch. */
  readonly savedAt?: number;
  /** Why the last save failed. A save that succeeds clears it. */
  readonly error?: string | undefined;
  /** Why the file shows as plain text: its language package did not load. */
  readonly plainBecause?: string;
  /** Counts opens, so a view never shows another open's state. */
  readonly generation: number;
}

/** How the project's Inspector answers the editor's Reveal in tree and View diff. */
export interface Navigator {
  readonly reveal: (path: string) => void;
  readonly diff: (path: string) => void;
  /** Files with a tracked change whose diff the Inspector can show. */
  readonly changed: ReadonlySet<string>;
}

export interface EditorSnapshot {
  /** The open document of each project, by project id. */
  readonly docs: ReadonlyMap<string, EditorDoc>;
  /**
   * Unsaved text is about to go: the document's project, and the path that
   * would open in its place, or none when the editor would close.
   */
  readonly asking?: { readonly projectId: string; readonly next?: string } | undefined;
  readonly navigators: ReadonlyMap<string, Navigator>;
}

/** What the unsaved question's answer did. */
export type Answer = "kept" | "closed" | "replaced";

/** The first range of a file over 10 MiB, which opens read-only. */
const RANGE_BYTES = 1024 * 1024;

/** Why a file shows no text, by the backend's reason, for a project on `host`. */
const NO_TEXT: Readonly<Record<MetadataReasonSpec, (host: string) => string>> = {
  tooLarge: (host) => `Over 100 MiB, too large to open here. Open it in a terminal on ${host}.`,
  binary: (host) => `Binary file. Open it in a terminal on ${host}.`,
  privateKey: () => "Private key contents are never shown.",
  notRegularFile: () => "Not a regular file, so it is not opened.",
};

function message(error: unknown, fallback: string): string {
  return error instanceof Error && error.message ? error.message : fallback;
}

/** No one may write a file whose mode has no write bit. Absent mode: unknown, so editable. */
function modeReadOnly(mode: number | null): string | undefined {
  return mode !== null && (mode & 0o222) === 0
    ? "Read-only: the file's permissions allow no writes."
    : undefined;
}

export class EditorStore {
  readonly #load: () => Promise<Editor>;
  #editor: Promise<Editor> | undefined;
  readonly #listeners = new Set<() => void>();
  #snapshot: EditorSnapshot = { docs: new Map(), navigators: new Map() };
  // Private per project: none of it reaches a snapshot.
  readonly #states = new Map<string, EditorState>();
  readonly #saved = new Map<string, Text>();
  readonly #views = new Map<string, EditorView>();
  readonly #sources = new Map<string, OpenRequest>();
  readonly #next = new Map<string, OpenRequest>();
  readonly #focus = new Set<string>();
  /** The write in flight for a project, until it settles. */
  readonly #writing = new Map<string, Promise<boolean>>();
  /** Only the most recent navigation may resume after a project write. */
  readonly #waiting = new Map<string, symbol>();
  #generation = 0;

  /** `load` brings in the editor chunk; tests may pass it in directly. */
  constructor(load: () => Promise<Editor> = () => import("./codemirror.ts")) {
    this.#load = load;
  }

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  getSnapshot = (): EditorSnapshot => this.#snapshot;

  #set(next: Partial<EditorSnapshot>): void {
    this.#snapshot = { ...this.#snapshot, ...next };
    for (const listener of this.#listeners) listener();
  }

  #doc(projectId: string, change: Partial<EditorDoc>, generation?: number): void {
    const doc = this.#snapshot.docs.get(projectId);
    if (!doc || (generation !== undefined && doc.generation !== generation)) return;
    const docs = new Map(this.#snapshot.docs);
    docs.set(projectId, { ...doc, ...change });
    this.#set({ docs });
  }

  #editorChunk(): Promise<Editor> {
    this.#editor ??= this.#load().catch((error: unknown) => {
      // A failed chunk load may succeed later, after a reconnect or a retry.
      this.#editor = undefined;
      throw error;
    });
    return this.#editor;
  }

  /** Claim the pending navigation after a write, unless a later request replaced it. */
  #deferNavigation(projectId: string): () => boolean {
    const intent = Symbol();
    this.#waiting.set(projectId, intent);
    return () => {
      if (this.#waiting.get(projectId) !== intent) return false;
      this.#waiting.delete(projectId);
      return true;
    };
  }

  /**
   * Opens a file over its project's work area. The same file again only shows
   * it. Another file in place of one with unsaved text asks first.
   */
  open(request: OpenRequest): void {
    const current = this.#snapshot.docs.get(request.projectId);
    this.#waiting.delete(request.projectId);
    this.#focus.add(request.projectId);
    if (current?.path === request.path) {
      this.#views.get(request.projectId)?.focus();
      return;
    }
    // The write in flight may land text the user has undone since: the ask
    // waits for it, then the unsaved question applies to what the host holds.
    const writing = this.#writing.get(request.projectId);
    if (writing) {
      const latest = this.#deferNavigation(request.projectId);
      void writing.then(() => {
        if (latest()) this.open(request);
      });
      return;
    }
    if (current?.dirty) {
      this.#next.set(request.projectId, request);
      this.#set({ asking: { projectId: request.projectId, next: request.path } });
      return;
    }
    this.#replace(request);
  }

  #replace(request: OpenRequest): void {
    const { projectId, path } = request;
    this.#drop(projectId);
    const generation = ++this.#generation;
    const docs = new Map(this.#snapshot.docs);
    docs.set(projectId, {
      projectId,
      projectName: request.projectName,
      host: request.host,
      path,
      language: languageOf(path),
      body: { kind: "loading" },
      dirty: false,
      saving: false,
      generation,
    });
    this.#sources.set(projectId, request);
    this.#set({ docs });
    void this.#read(request, generation);
  }

  async #read(request: OpenRequest, generation: number): Promise<void> {
    const { projectId, path, files, scope } = request;
    const current = () => this.#snapshot.docs.get(projectId)?.generation === generation;
    try {
      const [editor, file] = await Promise.all([
        this.#editorChunk(),
        files.read(projectId, path, scope),
      ]);
      if (!current()) return;
      let text: string;
      let body: Extract<DocBody, { kind: "text" }>;
      const language = languageOf(path);
      if (file.kind === "metadataOnly") {
        const reason = NO_TEXT[file.reason](request.host);
        this.#doc(projectId, { body: { kind: "none", reason } }, generation);
        return;
      }
      if (file.kind === "readOnlyRange") {
        const range = await files.readRange(projectId, path, 0, RANGE_BYTES, scope);
        if (!current()) return;
        text = new TextDecoder().decode(range.bytes);
        body = {
          kind: "text",
          readOnly: "Read-only: over 10 MiB. The first 1 MiB is shown.",
          indent: detectIndent(text, language.id),
          bom: false,
          mixed: false,
        };
      } else {
        // The backend sends text as UTF-8 with LF endings, whatever the file's own.
        text = new TextDecoder().decode(file.bytes);
        const readOnly = modeReadOnly(file.entry.mode);
        body = {
          kind: "text",
          ...(readOnly ? { readOnly } : {}),
          indent: detectIndent(text, language.id),
          encoding: file.encoding,
          bom: file.bom,
          lineEnding: file.lineEnding,
          mixed: file.mixedLineEndings,
        };
      }
      const state = editor.createDocument({
        text,
        label: `Edit ${path}`,
        readOnly: body.readOnly !== undefined,
        indent: body.indent,
        save: () => void this.save(projectId),
      });
      this.#states.set(projectId, state);
      this.#saved.set(projectId, state.doc);
      this.#doc(projectId, { body }, generation);
      if (language.id !== "plain") void this.#highlight(projectId, editor, language, generation);
    } catch (error) {
      if (current())
        this.#doc(
          projectId,
          { body: { kind: "none", reason: message(error, "The file could not be read.") } },
          generation,
        );
    }
  }

  /**
   * Loads the language package and applies it. The file remains visible with its original
   * permissions if the language package cannot load.
   */
  async #highlight(
    projectId: string,
    editor: Editor,
    language: Language,
    generation: number,
  ): Promise<void> {
    const current = () => this.#snapshot.docs.get(projectId)?.generation === generation;
    try {
      const effect = await editor.languageEffect(language.id);
      if (current()) this.#apply(projectId, effect);
    } catch {
      if (current())
        this.#doc(
          projectId,
          {
            language: PLAIN,
            plainBecause: `${language.label} highlighting could not load. The file is shown as plain text.`,
          },
          generation,
        );
    }
  }

  /** Applies an effect to the shown view, or to the kept state when none is shown. */
  #apply(projectId: string, effect: StateEffect<unknown>): void {
    const view = this.#views.get(projectId);
    if (view) view.dispatch({ effects: effect });
    else {
      const state = this.#states.get(projectId);
      if (state) this.#states.set(projectId, state.update({ effects: effect }).state);
    }
  }

  /**
   * Shows the project's document in `parent` and keeps every change it makes.
   * `caret` hears each change of the cursor or the text. Returns the detach,
   * which keeps the state (text, history, selection) for the next attach.
   */
  attach(
    projectId: string,
    parent: HTMLElement,
    caret: (position: { line: number; column: number }) => void,
  ): () => void {
    const state = this.#states.get(projectId);
    const editor = this.#editor;
    if (!state || !editor) return () => {};
    let view: EditorView | undefined;
    let detached = false;
    void editor.then((cm) => {
      if (detached || this.#states.get(projectId) !== state) return;
      view = cm.mountView(parent, state, (shown, transactions) => {
        this.#states.set(projectId, shown.state);
        if (transactions.some((tr) => tr.docChanged)) this.#changed(projectId, cm, shown.state);
        if (transactions.some((tr) => tr.docChanged || tr.selection))
          caret(cm.caretOf(shown.state));
      });
      this.#views.set(projectId, view);
      caret(cm.caretOf(state));
      if (this.#focus.delete(projectId)) view.focus();
    });
    return () => {
      detached = true;
      if (!view) return;
      if (this.#views.get(projectId) === view) {
        this.#states.set(projectId, view.state);
        this.#views.delete(projectId);
      }
      view.destroy();
    };
  }

  #changed(projectId: string, cm: Editor, state: EditorState): void {
    const saved = this.#saved.get(projectId);
    const dirty = saved === undefined || !cm.sameText(state.doc, saved);
    if (this.#snapshot.docs.get(projectId)?.dirty !== dirty) this.#doc(projectId, { dirty });
  }

  /** Moves focus into the shown document. False when there is none to focus. */
  focus(projectId: string): boolean {
    const view = this.#views.get(projectId);
    if (!view) return false;
    view.focus();
    return true;
  }

  /**
   * Writes the document's text in the scope it was read in, as the file's own
   * encoding, byte order mark and line endings. True once the host confirms.
   * One write per document at a time; a read-only one is never written.
   */
  save(projectId: string): Promise<boolean> {
    const doc = this.#snapshot.docs.get(projectId);
    if (!doc || doc.saving) return Promise.resolve(false);
    const write = this.#save(projectId);
    this.#writing.set(projectId, write);
    void write.then(() => {
      if (this.#writing.get(projectId) === write) this.#writing.delete(projectId);
    });
    return write;
  }

  async #save(projectId: string): Promise<boolean> {
    const doc = this.#snapshot.docs.get(projectId);
    const source = this.#sources.get(projectId);
    const state = this.#states.get(projectId);
    if (!doc || !source || !state) return false;
    if (doc.body.kind !== "text" || doc.body.readOnly !== undefined) return false;
    const { body, generation } = doc;
    const written = state.doc;
    this.#doc(projectId, { saving: true });
    try {
      await source.files.write(projectId, source.scope, source.path, written.toString(), {
        encoding: body.encoding ?? null,
        bom: body.bom,
        lineEnding: body.lineEnding ?? null,
      });
      if (this.#snapshot.docs.get(projectId)?.generation !== generation) return true;
      this.#saved.set(projectId, written);
      const cm = await this.#editorChunk();
      const now = this.#states.get(projectId);
      const dirty = now ? !cm.sameText(now.doc, written) : false;
      this.#doc(
        projectId,
        { saving: false, dirty, savedAt: Date.now(), error: undefined },
        generation,
      );
      return true;
    } catch (error) {
      this.#doc(
        projectId,
        { saving: false, error: message(error, "The file could not be saved.") },
        generation,
      );
      return false;
    }
  }

  /**
   * Closes the project's document. A write in flight settles first, since it
   * may land text the user has undone since; then unsaved text asks first.
   * True once closed; false while it asks.
   */
  async close(projectId: string): Promise<boolean> {
    this.#waiting.delete(projectId);
    const writing = this.#writing.get(projectId);
    if (writing) {
      const latest = this.#deferNavigation(projectId);
      await writing;
      if (!latest()) return false;
      return this.close(projectId);
    }
    const doc = this.#snapshot.docs.get(projectId);
    if (!doc) return true;
    if (doc.dirty) {
      this.#next.delete(projectId);
      this.#set({ asking: { projectId } });
      return false;
    }
    this.#remove(projectId);
    return true;
  }

  /**
   * The answer to the unsaved question. Keep editing stays. Discard drops the
   * text. Save and close writes it first and stays, text and all, if the
   * write fails or the text changed while it ran. Then the editor closes, or
   * opens the file that asked.
   */
  async answer(choice: "keep" | "discard" | "save"): Promise<Answer> {
    const asking = this.#snapshot.asking;
    if (!asking) return "kept";
    const { projectId } = asking;
    const next = this.#next.get(projectId);
    this.#next.delete(projectId);
    this.#set({ asking: undefined });
    if (choice === "keep") return "kept";
    if (choice === "save") {
      const generation = this.#snapshot.docs.get(projectId)?.generation;
      const latest = this.#deferNavigation(projectId);
      const saved = await this.save(projectId);
      if (!latest() || !saved) return "kept";
      // Text typed while the write ran is not in the file: it stays, with the editor.
      const doc = this.#snapshot.docs.get(projectId);
      if (!doc || doc.generation !== generation || doc.dirty) return "kept";
    }
    if (next) {
      this.#replace(next);
      return "replaced";
    }
    this.#remove(projectId);
    return "closed";
  }

  #drop(projectId: string): void {
    this.#waiting.delete(projectId);
    this.#views.get(projectId)?.destroy();
    this.#views.delete(projectId);
    this.#states.delete(projectId);
    this.#saved.delete(projectId);
    this.#sources.delete(projectId);
  }

  #remove(projectId: string): void {
    this.#drop(projectId);
    this.#focus.delete(projectId);
    const docs = new Map(this.#snapshot.docs);
    docs.delete(projectId);
    this.#set({ docs });
  }

  /** The project's Inspector registers how it reveals a file and shows a diff. */
  setNavigator(projectId: string, navigator: Navigator | undefined): void {
    const navigators = new Map(this.#snapshot.navigators);
    if (navigator) navigators.set(projectId, navigator);
    else navigators.delete(projectId);
    this.#set({ navigators });
  }
}
