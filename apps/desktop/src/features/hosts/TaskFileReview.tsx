// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  useCallback,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/Button.tsx";
import { Field, Textarea } from "@/design/Field.tsx";
import { GitDiffTab } from "@/features/inspector/GitDiffTab.tsx";
import { SendNotesDialog } from "@/features/inspector/SendNotesDialog.tsx";
import type { TaskLineDraft } from "./task-line-drafts.ts";
import type { DiffNoteAnchor } from "@/features/inspector/diff-editor.ts";
import type { ProjectAgentTarget } from "@/features/inspector/diff-note-delivery.ts";
import { visibleText } from "@/features/terminal/visible-text.ts";
import { diffNoteByteLength, MAX_DIFF_NOTE_BYTES } from "@/ipc/diff-notes.ts";
import type { GitClient, GitDiffScopeSpec, GitDiffView } from "@/ipc/git.ts";
import type { GitCommittedFileView, TaskCheckoutSelection } from "@/ipc/projects.ts";

/** A task note is drafted against the selected checkout and line, never the parent project's notes. */
export function TaskFileReview({
  shell,
  hostId,
  selection,
  path,
  scope,
  head,
  comparison,
}: {
  shell: Workbench;
  hostId: string | null;
  selection: TaskCheckoutSelection;
  path: string;
  scope: GitDiffScopeSpec;
  head: string | null;
  comparison?: { base: string; mergeBase: string; file: GitDiffView };
}) {
  const committedFile = comparison?.file;
  const git = useMemo<Pick<GitClient, "diff">>(
    () => ({
      diff: (_id, file, side) =>
        committedFile
          ? Promise.resolve(committedFile)
          : shell.projects.taskDiff(selection, file, side ?? scope),
    }),
    [shell.projects, selection, scope, committedFile],
  );
  const store = shell.diffNotes.taskDrafts;
  // The SSH prefix identifies a connection for IPC. The suffix identifies the checkout.
  const draftIdentity =
    hostId === null ? selection.identity : selection.identity.replace(/^\d+:(?=.)/u, "");
  const checkoutKey = JSON.stringify([
    hostId,
    selection.projectId,
    selection.projectPath,
    draftIdentity,
    selection.branch,
    selection.path,
  ]);
  const notes = useSyncExternalStore(store.subscribe, () => store.read(checkoutKey));
  const [editing, setEditing] = useState<TaskLineDraft>();
  const draft = editing && (notes.find((note) => note.id === editing.id) ?? editing);
  const [preview, setPreview] = useState<{
    payload: string;
    targets: ProjectAgentTarget[];
    notes: readonly TaskLineDraft[];
  }>();
  const [canCancel, setCanCancel] = useState(true);
  const [findingTargets, setFindingTargets] = useState(false);
  const [sent, setSent] = useState(false);
  const generation = useRef(0);
  const opener = useRef<HTMLButtonElement | null>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  useLayoutEffect(
    () => () => {
      generation.current++;
    },
    [],
  );
  useLayoutEffect(() => {
    if (editing && !preview) input.current?.focus();
  }, [editing, preview]);
  const base = comparison?.base;
  const mergeBase = comparison?.mergeBase;
  const start = useCallback(
    (anchor: DiffNoteAnchor, trigger: HTMLButtonElement) => {
      if (!head) return;
      generation.current++;
      setFindingTargets(false);
      opener.current = trigger;
      setSent(false);
      setPreview(undefined);
      const id = JSON.stringify([
        path,
        scope,
        head,
        base,
        mergeBase,
        anchor.side,
        anchor.startLine,
        anchor.endLine,
        anchor.quoted,
      ]);
      setEditing({ id, path, scope, head, base, mergeBase, anchor, body: "" });
    },
    [path, scope, head, base, mergeBase],
  );
  const close = () => {
    generation.current++;
    setFindingTargets(false);
    setPreview(undefined);
    setCanCancel(true);
  };
  const stop = () => {
    close();
    setEditing(undefined);
    if (opener.current?.isConnected) opener.current.focus();
  };
  const invalid = notes.some(
    (note) =>
      !note.body.trim() ||
      diffNoteByteLength({ path: note.path, quoted: note.anchor.quoted, body: note.body }) >
        MAX_DIFF_NOTE_BYTES,
  );
  const reviewNotes = async () => {
    const request = ++generation.current;
    if (hostId !== null) {
      setFindingTargets(true);
      await shell.runtimeTabs.retryTaskCheckout(hostId, selection);
      if (request !== generation.current) return;
      setFindingTargets(false);
      if (store.read(checkoutKey) !== notes) return;
    }
    const payload = visibleText(
      notes
        .map((note) =>
          [
            selection.branch +
              " (" +
              (note.base ? note.mergeBase + "..." + note.head : note.scope) +
              ")",
            note.path +
              ":" +
              (note.anchor.side === "old" ? "old " : "") +
              "L" +
              String(note.anchor.startLine),
            "> " + note.anchor.quoted,
            note.body.trim(),
          ].join("\n"),
        )
        .join("\n\n"),
      Infinity,
    );
    setPreview({
      payload,
      notes,
      targets: shell.diffNotes.targets(selection.projectId, undefined, selection),
    });
  };
  return (
    <>
      <GitDiffTab
        git={git}
        project={selection.projectId}
        path={path}
        scope={scope}
        {...(comparison ? { comparisonLabel: comparison.base + " to " + selection.branch } : {})}
        {...(head ? { onAddLineNote: start } : {})}
      />
      {draft && (
        <section aria-label="Task line note">
          <p>
            <code>
              {visibleText(draft.path)} · {draft.anchor.side === "old" ? "Old" : "New"} line{" "}
              {draft.anchor.startLine}
            </code>
          </p>
          <pre>{visibleText(draft.anchor.quoted, Infinity)}</pre>
          <Field label="Line note">
            {(control) => (
              <Textarea
                {...control}
                ref={input}
                value={draft.body}
                maxLength={MAX_DIFF_NOTE_BYTES}
                onChange={(e) => store.save(checkoutKey, { ...draft, body: e.target.value })}
              />
            )}
          </Field>
          {diffNoteByteLength({ path: draft.path, quoted: draft.anchor.quoted, body: draft.body }) >
            MAX_DIFF_NOTE_BYTES && <p role="alert">The note and quoted line exceed 4 KiB.</p>}
          <Button
            onClick={() => {
              store.remove(checkoutKey, [draft]);
              stop();
            }}
          >
            Discard note
          </Button>
        </section>
      )}
      {notes.length > 0 && (
        <section aria-label="Pending task notes">
          <ul>
            {notes.map((note) => (
              <li key={note.id}>
                <Button onClick={() => setEditing(note)}>
                  {visibleText(note.path)} · {note.anchor.side === "old" ? "Old" : "New"} line{" "}
                  {note.anchor.startLine}
                </Button>
              </li>
            ))}
          </ul>
          <Button
            disabled={invalid || findingTargets}
            busy={findingTargets}
            onClick={() => void reviewNotes()}
          >
            {notes.length === 1
              ? "Review line note"
              : "Review " + String(notes.length) + " line notes"}
          </Button>
        </section>
      )}
      {sent && <output>Notes pasted into the selected agent.</output>}
      {preview && (
        <SendNotesDialog
          title={preview.notes.length === 1 ? "Send task line note" : "Send task line notes"}
          noteCount={preview.notes.length}
          formatted={preview.payload}
          targets={preview.targets}
          canCancelPending={canCancel}
          onClose={close}
          onSent={() => {
            store.remove(checkoutKey, preview.notes);
            stop();
            setSent(true);
          }}
          onSend={async (pane, confirmation) => {
            const request = generation.current;
            const changed = () =>
              request !== generation.current || store.read(checkoutKey) !== preview.notes
                ? "The selected note changed."
                : undefined;
            const target = preview.targets.find((t) => t.paneId === pane);
            if (!target) return { ok: false, reason: "The selected agent session changed." };
            try {
              return await shell.agentContext.sendAgentContext(
                selection.projectId,
                target,
                preview.payload,
                confirmation,
                {
                  checkout: selection,
                  sourceProblem: changed,
                  verifySource: async () => {
                    setCanCancel(true);
                    // Re-read only the files that carry notes, each one once.
                    const committed = new Map<string, Promise<GitCommittedFileView>>();
                    const readCommitted = (note: TaskLineDraft & { base: string }) => {
                      const key = JSON.stringify([note.base, note.path]);
                      let read = committed.get(key);
                      if (!read) {
                        read = shell.projects.taskCommittedFile(selection, note.base, note.path);
                        committed.set(key, read);
                      }
                      return read;
                    };
                    const lines = await Promise.all(
                      preview.notes.map(async (note) => {
                        if (note.base) {
                          const read = await readCommitted({ ...note, base: note.base });
                          return (
                            read.mergeBase === note.mergeBase &&
                            read.head === note.head &&
                            read.preview.kind === "diff" &&
                            matchesLine(read.preview.file, note.path, note.anchor)
                          );
                        }
                        const diff = await shell.projects.taskDiff(
                          selection,
                          note.path,
                          note.scope,
                        );
                        return matchesLine(diff, note.path, note.anchor) ? note.head : false;
                      }),
                    );
                    // The working tree head is read after its diffs, as one status read.
                    const working = lines.filter((line) => typeof line === "string");
                    let currentHead: string | null = null;
                    if (working.length) {
                      const status = await shell.projects.taskStatus(selection);
                      currentHead =
                        status.stale || status.branch.name !== selection.branch
                          ? null
                          : status.branch.oid;
                    }
                    if (
                      changed() ||
                      lines.some((line) => line === false) ||
                      working.some((noteHead) => noteHead !== currentHead)
                    )
                      return "The reviewed checkout or line changed. Review the diff again.";
                    setCanCancel(false);
                    return undefined;
                  },
                },
              );
            } finally {
              if (request === generation.current) setCanCancel(true);
            }
          }}
        />
      )}
    </>
  );
}

function matchesLine(diff: GitDiffView, path: string, anchor: DiffNoteAnchor): boolean {
  return (
    diff.path === path &&
    diff.content.kind === "patch" &&
    diff.content.hunks.some((hunk) =>
      hunk.lines.some(
        (line) =>
          (anchor.side === "old" ? line.oldLine : line.newLine) === anchor.startLine &&
          line.text.replaceAll("\r\n", "\n").replaceAll("\r", "") === anchor.quoted,
      ),
    )
  );
}
