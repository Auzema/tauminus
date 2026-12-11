// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { DiffNoteAnchor } from "@/features/inspector/diff-editor.ts";
import type { GitDiffScopeSpec } from "@/ipc/git.ts";

export interface TaskLineDraft {
  id: string;
  path: string;
  scope: GitDiffScopeSpec;
  head: string;
  base: string | undefined;
  mergeBase: string | undefined;
  anchor: DiffNoteAnchor;
  body: string;
}

const empty: readonly TaskLineDraft[] = [];
export class TaskLineDrafts {
  readonly #notes = new Map<string, readonly TaskLineDraft[]>();
  readonly #listeners = new Set<() => void>();
  subscribe = (listener: () => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };
  read(checkout: string): readonly TaskLineDraft[] {
    return this.#notes.get(checkout) ?? empty;
  }
  save(checkout: string, draft: TaskLineDraft) {
    const notes = this.read(checkout);
    this.#notes.set(
      checkout,
      notes.some((n) => n.id === draft.id)
        ? notes.map((n) => (n.id === draft.id ? draft : n))
        : [...notes, draft],
    );
    for (const listener of this.#listeners) listener();
  }
  remove(checkout: string, versions: readonly TaskLineDraft[]) {
    const notes = this.read(checkout).filter((note) => !versions.includes(note));
    if (notes.length) this.#notes.set(checkout, notes);
    else this.#notes.delete(checkout);
    for (const listener of this.#listeners) listener();
  }
}
