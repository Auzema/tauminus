// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ErrorCode } from "./bindings.ts";
import {
  diffNoteByteLength,
  type DiffNoteSideSpec,
  type DiffNotesClient,
  type DiffNoteVersionSpec,
  type DiffNoteView,
  isBlankDiffNoteBody,
  isValidDiffNotePath,
  MAX_DIFF_NOTE_BYTES,
  MAX_DIFF_NOTES_PER_PROJECT,
  type PreparedDiffNotesView,
  type SaveDiffNoteSpec,
} from "./diff-notes.ts";
import { SessionCommandError } from "./sessions.ts";

function compareText(a: string, b: string): number {
  if (a === b) return 0;
  const left = Array.from(a);
  const right = Array.from(b);
  const len = Math.min(left.length, right.length);
  for (let i = 0; i < len; i += 1) {
    const diff = (left[i]!.codePointAt(0) ?? 0) - (right[i]!.codePointAt(0) ?? 0);
    if (diff !== 0) return diff;
  }
  return left.length - right.length;
}

function sideRank(side: DiffNoteSideSpec): number {
  return side === "old" ? 0 : 1;
}

function compareDiffNotes(a: DiffNoteView, b: DiffNoteView): number {
  return (
    compareText(a.path, b.path) ||
    a.startLine - b.startLine ||
    a.endLine - b.endLine ||
    sideRank(a.side) - sideRank(b.side) ||
    a.createdMs - b.createdMs ||
    compareText(a.id, b.id)
  );
}

function sanitizeDiffNoteText(text: string): string {
  // Keep line breaks and tab indentation while stripping terminal controls (including ESC and CSI).
  return text
    .replaceAll("\r\n", "\n")
    .replaceAll("\r", "\n")
    .replaceAll(/[^\P{Cc}\n\t]/gu, "");
}

function splitRustLines(text: string): string[] {
  if (text.length === 0) return [];
  const trimmed = text.endsWith("\n") ? text.slice(0, -1) : text;
  return trimmed.split("\n");
}

function formatDiffNotes(notes: readonly DiffNoteView[]): string | null {
  if (notes.length === 0) return null;
  const ordered = [...notes].toSorted(compareDiffNotes);
  const sections: string[] = [];
  for (const note of ordered) {
    const cleanPath = sanitizeDiffNoteText(note.path);
    const body = sanitizeDiffNoteText(note.body).replace(/\n+$/u, "");
    let block = `${cleanPath}:L${String(note.startLine)}`;
    if (note.endLine !== note.startLine) {
      block += `-L${String(note.endLine)}`;
    }
    if (note.side === "old") {
      block += " (old)";
    }
    for (const line of splitRustLines(sanitizeDiffNoteText(note.quoted))) {
      block += `\n> ${line}`;
    }
    if (body) block += `\n${body}`;
    sections.push(block);
  }
  if (sections.length === 0) return null;
  const payload = sections.join("\n\n").replace(/[\r\n]+$/u, "");
  return payload.length > 0 ? payload : null;
}

const UTF8 = new TextEncoder();
const MAX_ID_BYTES = 256;

function failure(code: ErrorCode, message: string): SessionCommandError {
  return new SessionCommandError({ code, message });
}

function checkIdentifier(what: string, value: string): void {
  if (value.length === 0 || value.includes("\0")) {
    throw failure("invalid_argument", `${what} is empty or contains NUL`);
  }
  if (UTF8.encode(value).length > MAX_ID_BYTES) {
    throw failure("limit_reached", `${what} exceeds ${String(MAX_ID_BYTES)} bytes`);
  }
}

function validateSpec(note: SaveDiffNoteSpec, resolvedId: string): void {
  checkIdentifier("project id", note.projectId);
  checkIdentifier("diff note id", resolvedId);
  if (diffNoteByteLength(note) > MAX_DIFF_NOTE_BYTES) {
    throw failure("limit_reached", `the note exceeds ${String(MAX_DIFF_NOTE_BYTES)} bytes`);
  }
  if (!isValidDiffNotePath(note.path)) {
    throw failure("invalid_argument", "the path is blank or contains control characters");
  }
  if (
    !Number.isInteger(note.startLine) ||
    !Number.isInteger(note.endLine) ||
    note.startLine < 1 ||
    note.endLine < note.startLine
  ) {
    throw failure("invalid_argument", "the line range is invalid");
  }
  if (note.quoted.includes("\0") || note.body.includes("\0")) {
    throw failure("invalid_argument", "the note contains NUL");
  }
  if (isBlankDiffNoteBody(note.body)) {
    throw failure("invalid_argument", "the note body is blank");
  }
}

export function fakeDiffNotes(): DiffNotesClient {
  const byProject = new Map<string, Map<string, DiffNoteView>>();
  const pending = new WeakSet<DiffNoteView>();
  let nextSerial = 1;
  let clockMs = 1_700_000_000_000;

  const projectMap = (projectId: string): Map<string, DiffNoteView> => {
    let notes = byProject.get(projectId);
    if (!notes) {
      notes = new Map();
      byProject.set(projectId, notes);
    }
    return notes;
  };

  return {
    list(projectId) {
      checkIdentifier("project id", projectId);
      const notes = byProject.get(projectId);
      if (!notes) return Promise.resolve([]);
      return Promise.resolve([...notes.values()].toSorted(compareDiffNotes));
    },

    save(spec) {
      const id = spec.id ?? `note-${String(nextSerial++)}`;
      validateSpec(spec, id);
      const notes = projectMap(spec.projectId);
      const existing = notes.get(id);
      if (!existing && notes.size >= MAX_DIFF_NOTES_PER_PROJECT) {
        throw failure(
          "limit_reached",
          `at most ${String(MAX_DIFF_NOTES_PER_PROJECT)} diff notes can be kept per project`,
        );
      }
      const saved: DiffNoteView = {
        id,
        projectId: spec.projectId,
        path: spec.path,
        side: spec.side,
        startLine: spec.startLine,
        endLine: spec.endLine,
        quoted: spec.quoted,
        body: spec.body,
        createdMs: existing ? existing.createdMs : (clockMs += 1),
        revision: existing ? existing.revision + 1 : 1,
      };
      notes.set(id, saved);
      return Promise.resolve({ ...saved });
    },

    delete(projectId, id) {
      checkIdentifier("project id", projectId);
      checkIdentifier("diff note id", id);
      const notes = byProject.get(projectId);
      return Promise.resolve(notes ? notes.delete(id) : false);
    },

    prepareSend(projectId): Promise<PreparedDiffNotesView | null> {
      checkIdentifier("project id", projectId);
      const notes = byProject.get(projectId);
      if (!notes || notes.size === 0) return Promise.resolve(null);
      const ordered = [...notes.values()].toSorted(compareDiffNotes);
      const payload = formatDiffNotes(ordered);
      if (!payload) return Promise.resolve(null);
      return Promise.resolve({
        payload,
        notes: ordered.map((note) => ({ id: note.id, revision: note.revision })),
      });
    },

    async setPending(projectId, versions, reserve) {
      checkIdentifier("project id", projectId);
      if (!versions.length || versions.length > MAX_DIFF_NOTES_PER_PROJECT) {
        throw failure("invalid_argument", "Invalid note delivery size.");
      }
      const notes = byProject.get(projectId);
      const ids = new Set<string>();
      const matching: DiffNoteView[] = [];
      for (const { id, revision } of versions) {
        checkIdentifier("diff note id", id);
        if (!Number.isInteger(revision) || revision < 1 || ids.has(id)) {
          throw failure("invalid_argument", "Invalid or repeated note revision.");
        }
        ids.add(id);
        const note = notes?.get(id);
        if (reserve && (!note || note.revision !== revision || pending.has(note))) {
          throw failure(
            "invalid_argument",
            "The notes changed or may already have reached the agent. Check the conversation before editing or removing the affected notes.",
          );
        }
        if (note?.revision === revision) matching.push(note);
      }
      for (const note of matching) {
        if (reserve) pending.add(note);
        else pending.delete(note);
      }
    },

    consume(projectId, expected: readonly DiffNoteVersionSpec[]): Promise<number> {
      checkIdentifier("project id", projectId);
      for (const entry of expected) {
        checkIdentifier("diff note id", entry.id);
      }
      const notes = byProject.get(projectId);
      if (!notes || notes.size === 0 || expected.length === 0) return Promise.resolve(0);
      let deleted = 0;
      for (const entry of expected) {
        const current = notes.get(entry.id);
        if (current && current.revision === entry.revision) {
          notes.delete(entry.id);
          deleted += 1;
        }
      }
      return Promise.resolve(deleted);
    },
  };
}

let shared: DiffNotesClient | undefined;

export function sharedFakeDiffNotes(): DiffNotesClient {
  shared ??= fakeDiffNotes();
  return shared;
}
