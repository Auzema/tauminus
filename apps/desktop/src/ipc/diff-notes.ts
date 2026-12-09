// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type CommandError,
  commands,
  type DiffNoteVersionSpec,
  type DiffNoteView,
  type PreparedDiffNotesView,
  type SaveDiffNoteSpec,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type {
  DiffNoteSideSpec,
  DiffNoteVersionSpec,
  DiffNoteView,
  PreparedDiffNotesView,
  SaveDiffNoteSpec,
} from "./bindings.ts";

export const MAX_DIFF_NOTES_PER_PROJECT = 200;
export const MAX_DIFF_NOTE_BYTES = 4 * 1024;

const UTF8 = new TextEncoder();

export function diffNoteByteLength(
  note: Pick<SaveDiffNoteSpec, "path" | "quoted" | "body">,
): number {
  return (
    UTF8.encode(note.path).length + UTF8.encode(note.quoted).length + UTF8.encode(note.body).length
  );
}

export function isValidDiffNotePath(path: string): boolean {
  return path.trim().length > 0 && !/\p{Cc}/u.test(path);
}

export function isBlankDiffNoteBody(body: string): boolean {
  return body.replaceAll(/\p{Cc}/gu, "").trim().length === 0;
}

export interface DiffNotesClient {
  list(projectId: string): Promise<DiffNoteView[]>;
  save(note: SaveDiffNoteSpec): Promise<DiffNoteView>;
  delete(projectId: string, id: string): Promise<boolean>;
  prepareSend(projectId: string): Promise<PreparedDiffNotesView | null>;
  setPending(
    projectId: string,
    notes: readonly DiffNoteVersionSpec[],
    pending: boolean,
  ): Promise<void>;
  consume(projectId: string, notes: readonly DiffNoteVersionSpec[]): Promise<number>;
}

type Result<T> = Promise<{ status: "ok"; data: T } | { status: "error"; error: CommandError }>;

async function unwrap<T>(result: Result<T>): Promise<T> {
  const outcome = await result;
  if (outcome.status === "error") throw new SessionCommandError(outcome.error);
  return outcome.data;
}

export const tauriDiffNotes: DiffNotesClient = {
  list: (projectId) => unwrap(commands.gitDiffNotesList(projectId)),
  save: (note) => unwrap(commands.gitDiffNotesSave(note)),
  delete: (projectId, id) => unwrap(commands.gitDiffNotesDelete(projectId, id)),
  prepareSend: (projectId) => unwrap(commands.gitDiffNotesPrepareSend(projectId)),
  setPending: async (projectId, notes, pending) => {
    await unwrap(commands.gitDiffNotesSetPending(projectId, [...notes], pending));
  },
  consume: (projectId, notes) => unwrap(commands.gitDiffNotesConsume(projectId, [...notes])),
};
