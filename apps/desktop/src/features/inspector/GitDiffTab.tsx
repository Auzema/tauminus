// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { DiffNoteSendOutcome, ProjectAgentTarget } from "./diff-note-delivery.ts";
import { Button } from "@/design/Button.tsx";
import { Field, Textarea } from "@/design/Field.tsx";
import type { UserSendOutcome } from "@/features/terminal/auto-input.ts";
import { onGitRefresh } from "@/ipc/git-refresh.ts";
import type {
  GitClient,
  GitDiffContentView,
  GitDiffHunkView,
  GitDiffScopeSpec,
} from "@/ipc/git.ts";
import {
  diffNoteByteLength,
  isBlankDiffNoteBody,
  isValidDiffNotePath,
  MAX_DIFF_NOTE_BYTES,
  MAX_DIFF_NOTES_PER_PROJECT,
  type DiffNotesClient,
  type DiffNoteSideSpec,
  type DiffNoteVersionSpec,
  type DiffNoteView,
  type PreparedDiffNotesView,
} from "@/ipc/index.ts";
import type { DiffNoteAnchor, DiffSelection } from "./diff-editor.ts";
import { SendNotesDialog } from "./SendNotesDialog.tsx";

interface NoteDraft {
  readonly id: string | null;
  readonly path: string;
  readonly side: DiffNoteSideSpec;
  readonly startLine: number;
  readonly endLine: number;
  readonly quoted: string;
}

interface SendPreviewState {
  readonly prepared: PreparedDiffNotesView;
  readonly targets: readonly ProjectAgentTarget[];
}

function formatNoteAnchor(note: {
  readonly path: string;
  readonly side: DiffNoteSideSpec;
  readonly startLine: number;
  readonly endLine: number;
}): string {
  const range =
    note.endLine !== note.startLine
      ? `L${String(note.startLine)}-L${String(note.endLine)}`
      : `L${String(note.startLine)}`;
  return `${note.path}:${range}${note.side === "old" ? " (old)" : ""}`;
}

function parseLocation(location: string | undefined): {
  hostLabel: string | undefined;
  projectName: string | undefined;
} {
  if (!location) return { hostLabel: undefined, projectName: undefined };
  const separator = location.indexOf(" / ");
  if (separator < 0) return { hostLabel: location, projectName: undefined };
  return {
    hostLabel: location.slice(0, separator),
    projectName: location.slice(separator + 3),
  };
}

export function GitDiffTab({
  git,
  project,
  path,
  scope = "head",
  openFile,
  location,
  diffNotes,
  agentTargets,
  sendNotes,
  sendSelection,
  onAddLineNote,
  comparisonLabel,
}: {
  git: Pick<GitClient, "diff">;
  project: string;
  path: string;
  scope?: GitDiffScopeSpec;
  openFile?: () => void;
  location?: string;
  diffNotes?: DiffNotesClient | undefined;
  sendSelection?: (payload: string) => void;
  comparisonLabel?: string;
  onAddLineNote?: (anchor: DiffNoteAnchor, trigger: HTMLButtonElement) => void;
  agentTargets?: (() => readonly ProjectAgentTarget[]) | undefined;
  sendNotes?:
    | ((
        target: ProjectAgentTarget,
        payload: string,
        sentNotes: readonly DiffNoteVersionSpec[],
      ) => Promise<DiffNoteSendOutcome>)
    | undefined;
}) {
  type Summary =
    | Exclude<GitDiffContentView, { kind: "patch" }>
    | Omit<Extract<GitDiffContentView, { kind: "patch" }>, "hunks">;
  const [content, setContent] = useState<Summary>();
  const hunks = useRef<GitDiffHunkView[]>([]);
  const [error, setError] = useState("");
  const [metadata, setMetadata] = useState<string[]>([]);
  const [wide, setWide] = useState<boolean | undefined>(false);
  const [notes, setNotes] = useState<DiffNoteView[]>([]);
  const [notesError, setNotesError] = useState("");
  const [draft, setDraft] = useState<NoteDraft | null>(null);
  const [draftBody, setDraftBody] = useState("");
  const [draftError, setDraftError] = useState("");
  const [savingNote, setSavingNote] = useState(false);
  const [selectedRange, setSelectedRange] = useState<DiffSelection | null>(null);
  const [showOtherFiles, setShowOtherFiles] = useState(false);
  const [sendPreview, setSendPreview] = useState<SendPreviewState | null>(null);
  const root = useRef<HTMLElement>(null);
  const body = useRef<HTMLDivElement>(null);
  const noteInput = useRef<HTMLTextAreaElement>(null);
  const noteOpener = useRef<HTMLButtonElement | null>(null);
  const noteList = useRef<HTMLElement>(null);
  const noteCount = useRef<HTMLSpanElement>(null);
  const activeProjectRef = useRef<string | undefined>(project);
  const notesTicket = useRef(0);
  const saveTicket = useRef(0);

  const [notesProject, setNotesProject] = useState(project);
  if (notesProject !== project) {
    setNotesProject(project);
    setNotes([]);
    setNotesError("");
    setShowOtherFiles(false);
    setSavingNote(false);
    setDraft(null);
    setDraftBody("");
    setDraftError("");
    setSelectedRange(null);
    setSendPreview(null);
  }

  useLayoutEffect(() => {
    activeProjectRef.current = project;
    return () => {
      activeProjectRef.current = undefined;
      notesTicket.current += 1;
    };
  }, [project]);

  const reloadNotes = useCallback(
    async (targetProject = project, preserveError = false) => {
      if (!diffNotes) return;
      const current = ++notesTicket.current;
      try {
        const listed = await diffNotes.list(targetProject);
        if (current === notesTicket.current && activeProjectRef.current === targetProject) {
          setNotes(listed);
          if (!preserveError) setNotesError("");
        }
      } catch (failure) {
        if (
          current === notesTicket.current &&
          activeProjectRef.current === targetProject &&
          !preserveError
        ) {
          setNotesError(failure instanceof Error ? failure.message : "Could not read diff notes.");
        }
      }
    },
    [diffNotes, project],
  );

  useEffect(() => {
    if (!diffNotes) return undefined;
    const targetProject = project;
    const current = ++notesTicket.current;
    void diffNotes.list(targetProject).then(
      (listed) => {
        if (current === notesTicket.current && activeProjectRef.current === targetProject) {
          setNotes(listed);
        }
      },
      (failure: unknown) => {
        if (current === notesTicket.current && activeProjectRef.current === targetProject) {
          setNotesError(failure instanceof Error ? failure.message : "Could not read diff notes.");
        }
      },
    );
    return () => {
      notesTicket.current += 1;
    };
  }, [diffNotes, project]);

  useLayoutEffect(() => {
    const el = root.current;
    if (!el) return undefined;
    const splitAt = 760;
    const style = getComputedStyle(el);
    const width = el.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
    // clientWidth is rounded. Leave a pane at the breakpoint to the observer's fractional width.
    setWide(width > 0 && Math.abs(width - splitAt) > 1 ? width >= splitAt : undefined);
    const observer = new ResizeObserver(([entry]) => {
      if (entry) setWide(entry.contentRect.width >= splitAt);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  useEffect(() => {
    let ticket = 0;
    const read = () => {
      const current = ++ticket;
      void git
        .diff(project, path, scope === "head" ? "tabHead" : scope)
        .then((value) => {
          if (current === ticket) {
            const next = value.content;
            setMetadata(value.metadata ?? []);
            hunks.current = next.kind === "patch" ? next.hunks : [];
            setContent(next.kind === "patch" ? { kind: "patch", stats: next.stats } : next);
            setError("");
          }
        })
        .catch((failure: unknown) => {
          if (current !== ticket) return;
          if (failure instanceof Error && "code" in failure && failure.code === "git_file_absent") {
            hunks.current = [];
            setMetadata([]);
            setContent({ kind: "empty" });
            setError("");
          } else {
            setError(failure instanceof Error ? failure.message : "Diff unavailable.");
          }
        });
    };
    read();
    const off = onGitRefresh((id) => {
      if (id === project) read();
    });
    return () => {
      ticket++;
      off();
    };
  }, [git, project, path, scope]);

  const startNote = useCallback(
    (anchor: DiffNoteAnchor, trigger: HTMLButtonElement) => {
      noteOpener.current = trigger;
      setDraft({
        id: null,
        path,
        side: anchor.side,
        startLine: anchor.startLine,
        endLine: anchor.endLine,
        quoted: anchor.quoted,
      });
      setDraftBody("");
      setDraftError("");
      setNotesError("");
    },
    [path],
  );

  const canSendSelection = Boolean(sendSelection);

  useLayoutEffect(() => {
    if (draft) noteInput.current?.focus();
  }, [draft]);

  const closeDraft = () => {
    const focused = document.activeElement;
    if (focused === document.body || noteInput.current?.closest("section")?.contains(focused)) {
      const opener = noteOpener.current;
      (opener?.isConnected ? opener : (noteList.current ?? noteCount.current))?.focus();
    }
    setDraft(null);
    setDraftBody("");
    setDraftError("");
  };

  useEffect(() => {
    const el = body.current;
    if (!el || content?.kind !== "patch" || wide === undefined) return undefined;
    const cancel = new AbortController();
    const mountOptions =
      diffNotes || canSendSelection || onAddLineNote
        ? {
            onAddNote: onAddLineNote ?? (diffNotes ? startNote : undefined),
            onSelectRange: setSelectedRange,
          }
        : undefined;
    void import("./diff-editor.ts")
      .then((m) => m.mountDiff(el, hunks.current, path, wide, cancel.signal, mountOptions))
      .catch((e: unknown) => {
        if (!cancel.signal.aborted) setError(e instanceof Error ? e.message : "Diff unavailable.");
      });
    return () => {
      cancel.abort();
      el.replaceChildren();
    };
  }, [content, diffNotes, path, startNote, wide, canSendSelection, onAddLineNote]);

  const stats = content && "stats" in content ? content.stats : undefined;
  const currentFileNotes = notes.filter((note) => note.path === path);
  const otherFileNotes = notes.filter((note) => note.path !== path);
  const shownNotes = showOtherFiles ? notes : currentFileNotes;

  const draftBytes = draft
    ? diffNoteByteLength({ path: draft.path, quoted: draft.quoted, body: draftBody })
    : 0;
  const overByteLimit = draftBytes > MAX_DIFF_NOTE_BYTES;
  const overCountLimit =
    draft !== null && draft.id === null && notes.length >= MAX_DIFF_NOTES_PER_PROJECT;
  const composerValidationError = overByteLimit
    ? `Note exceeds the ${String(MAX_DIFF_NOTE_BYTES)} byte (4 KiB) limit.`
    : overCountLimit
      ? `At most ${String(MAX_DIFF_NOTES_PER_PROJECT)} notes can be kept per project.`
      : draftError;

  const handleSaveNote = async () => {
    if (!diffNotes || !draft || savingNote || overByteLimit || overCountLimit) return;
    if (!isValidDiffNotePath(draft.path)) {
      setDraftError("The file path contains unsupported control characters.");
      return;
    }
    if (isBlankDiffNoteBody(draftBody)) {
      setDraftError("Enter a note before saving.");
      return;
    }
    const targetProject = project;
    const currentSave = ++saveTicket.current;
    setSavingNote(true);
    setDraftError("");
    setNotesError("");
    try {
      await diffNotes.save({
        id: draft.id,
        projectId: targetProject,
        path: draft.path,
        side: draft.side,
        startLine: draft.startLine,
        endLine: draft.endLine,
        quoted: draft.quoted,
        body: draftBody,
      });
      if (currentSave !== saveTicket.current || activeProjectRef.current !== targetProject) return;
      closeDraft();
      await reloadNotes(targetProject);
    } catch (failure) {
      if (currentSave === saveTicket.current && activeProjectRef.current === targetProject) {
        setDraftError(failure instanceof Error ? failure.message : "Could not save note.");
      }
    } finally {
      if (currentSave === saveTicket.current && activeProjectRef.current === targetProject) {
        setSavingNote(false);
      }
    }
  };

  const handleDeleteNote = async (id: string, trigger: HTMLButtonElement) => {
    if (!diffNotes) return;
    const targetProject = project;
    const current = ++notesTicket.current;
    setNotesError("");
    try {
      await diffNotes.delete(targetProject, id);
      if (activeProjectRef.current !== targetProject) return;
      if (document.activeElement === trigger) {
        const remaining = notes.some((note) => note.id !== id);
        (remaining ? noteList.current : noteCount.current)?.focus();
      }
      if (draft?.id === id) {
        setDraft(null);
        setDraftBody("");
        setDraftError("");
      }
      await reloadNotes(targetProject);
    } catch (failure) {
      if (current === notesTicket.current && activeProjectRef.current === targetProject) {
        setNotesError(failure instanceof Error ? failure.message : "Could not delete note.");
      }
    }
  };

  const handleOpenSend = async () => {
    if (!diffNotes || notes.length === 0) return;
    const targetProject = project;
    const current = ++notesTicket.current;
    setNotesError("");
    try {
      const prepared = await diffNotes.prepareSend(targetProject);
      if (current !== notesTicket.current || activeProjectRef.current !== targetProject) return;
      if (!prepared || prepared.notes.length === 0 || !prepared.payload) {
        setSendPreview(null);
        setNotes([]);
        setNotesError("No notes to send");
        return;
      }
      setSendPreview({ prepared, targets: agentTargets?.() ?? [] });
    } catch (failure) {
      if (current === notesTicket.current && activeProjectRef.current === targetProject) {
        setNotesError(failure instanceof Error ? failure.message : "Could not format notes.");
      }
    }
  };

  const handleConfirmSend = async (targetPaneId: string): Promise<UserSendOutcome> => {
    if (!diffNotes) {
      return { ok: false, reason: "Sending notes is unavailable in this view" };
    }
    const targetProject = project;
    const current = notesTicket.current;
    const target = sendPreview?.targets.find((item) => item.paneId === targetPaneId);
    if (!target || !sendPreview) return { ok: false, reason: "Select an agent session first" };
    let prepared: PreparedDiffNotesView | null;
    try {
      prepared = await diffNotes.prepareSend(targetProject);
    } catch (failure) {
      return {
        ok: false,
        reason: failure instanceof Error ? failure.message : "Could not read diff notes.",
      };
    }
    if (current !== notesTicket.current || activeProjectRef.current !== targetProject) {
      return { ok: false, reason: "Project changed before notes were sent" };
    }
    if (!prepared || prepared.notes.length === 0 || !prepared.payload) {
      notesTicket.current += 1;
      setNotes([]);
      setSendPreview({ ...sendPreview, prepared: { notes: [], payload: "" } });
      return { ok: false, reason: "No notes to send" };
    }
    const preview = sendPreview.prepared;
    if (
      preview.payload !== prepared.payload ||
      preview.notes.length !== prepared.notes.length ||
      prepared.notes.some(
        (note, i) =>
          note.id !== preview.notes[i]?.id || note.revision !== preview.notes[i]?.revision,
      )
    ) {
      setSendPreview({ ...sendPreview, prepared });
      return { ok: false, reason: "The notes changed. Review the updated preview before sending." };
    }
    if (!sendNotes) {
      return { ok: false, reason: "Sending notes is unavailable in this view" };
    }
    const outcome = await sendNotes(target, prepared.payload, prepared.notes);
    if (!outcome.ok && activeProjectRef.current === targetProject) {
      if ("reviewRemaining" in outcome) {
        try {
          const remaining = await diffNotes.prepareSend(targetProject);
          if (current === notesTicket.current && activeProjectRef.current === targetProject) {
            setSendPreview((active) =>
              active !== sendPreview
                ? active
                : remaining?.notes.length
                  ? { ...active, prepared: remaining }
                  : null,
            );
          }
        } catch {
          void reloadNotes(targetProject, true);
          return {
            ok: false,
            reason:
              "The earlier notes reached Chat. Close and reopen Send notes to review the remaining revisions.",
          };
        }
      }
      void reloadNotes(targetProject, true);
    }
    return outcome;
  };

  const { hostLabel: defaultHostLabel, projectName: defaultProjectName } = parseLocation(location);

  return (
    <section ref={root} className="git-diff-tab" aria-label={"Diff for " + path}>
      <header className="git-diff-head">
        <strong>
          {location && location + " / "}
          {path}
        </strong>
        <span>
          {comparisonLabel ??
            (scope === "staged"
              ? "Staged diff"
              : scope === "unstaged"
                ? "Working tree diff"
                : "Working tree \u2194 HEAD")}
        </span>
        {stats && !stats.binary && (
          <span>
            +{stats.additions} {"\u2212"}
            {stats.deletions}
          </span>
        )}
        {openFile && <button onClick={openFile}>Open file</button>}
        {sendSelection && (
          <Button
            size="sm"
            disabled={!selectedRange}
            reason="Select lines in the diff first"
            onMouseDown={(event) => event.preventDefault()}
            onClick={() => {
              if (selectedRange) sendSelection(selectedRange.context);
            }}
          >
            Send to agent
          </Button>
        )}
        {diffNotes ? (
          <span className="git-diff-notes-bar" data-diff-notes-controls="">
            <span data-testid="diff-note-count" ref={noteCount} tabIndex={-1}>
              {notes.length === 1 ? "1 note" : `${String(notes.length)} notes`}
            </span>
            {selectedRange ? (
              <Button
                size="sm"
                onMouseDown={(event) => event.preventDefault()}
                onClick={(event) => {
                  startNote(selectedRange, event.currentTarget);
                  setSelectedRange(null);
                }}
              >
                Add note
              </Button>
            ) : null}
            <Button
              size="sm"
              variant="primary"
              disabled={notes.length === 0}
              {...(notes.length === 0 ? { reason: "Add a note on a diff line first" } : {})}
              onClick={() => void handleOpenSend()}
            >
              Send notes
            </Button>
          </span>
        ) : null}
      </header>
      {diffNotes && notesError ? (
        <p role="alert" data-testid="diff-notes-error" className="diff-notes-error">
          {notesError}
        </p>
      ) : null}
      {diffNotes && draft ? (
        <section
          className="diff-note-composer"
          aria-label={`Note composer for ${formatNoteAnchor(draft)}`}
        >
          <div className="diff-note-composer-head">
            <strong>{formatNoteAnchor(draft)}</strong>
            <span className="diff-note-bytes">
              {draftBytes} / {MAX_DIFF_NOTE_BYTES} bytes
            </span>
          </div>
          {draft.quoted.length > 0 ? (
            <pre className="diff-note-quote">
              {draft.quoted
                .split("\n")
                .map((line) => `> ${line}`)
                .join("\n")}
            </pre>
          ) : null}
          <Field
            label="Note"
            {...(composerValidationError ? { error: composerValidationError } : {})}
          >
            {(control) => (
              <Textarea
                {...control}
                ref={noteInput}
                rows={3}
                value={draftBody}
                onChange={(event) => {
                  setDraftBody(event.target.value);
                  if (draftError) setDraftError("");
                }}
              />
            )}
          </Field>
          <div className="diff-note-composer-actions">
            <Button size="sm" variant="ghost" disabled={savingNote} onClick={closeDraft}>
              Cancel
            </Button>
            <Button
              size="sm"
              variant="primary"
              busy={savingNote}
              disabled={overByteLimit || overCountLimit}
              onClick={() => void handleSaveNote()}
            >
              Save note
            </Button>
          </div>
        </section>
      ) : null}
      {diffNotes && (shownNotes.length > 0 || otherFileNotes.length > 0) ? (
        <section className="diff-notes-list" aria-label="Diff notes" ref={noteList} tabIndex={-1}>
          {otherFileNotes.length > 0 ? (
            <div className="diff-notes-other-bar">
              <Button
                size="sm"
                variant="ghost"
                onClick={() => setShowOtherFiles((current) => !current)}
              >
                {showOtherFiles
                  ? "Show current file notes only"
                  : `Show ${String(otherFileNotes.length)} ${otherFileNotes.length === 1 ? "note" : "notes"} in other files`}
              </Button>
            </div>
          ) : null}
          {shownNotes.length > 0 ? (
            <ul>
              {shownNotes.map((note) => {
                const anchor = formatNoteAnchor(note);
                return (
                  <li key={note.id} className="diff-note-item" data-testid="diff-note-item">
                    <div className="diff-note-item-main">
                      <code className="diff-note-anchor">{anchor}</code>
                      <span className="diff-note-body">{note.body}</span>
                    </div>
                    <div className="diff-note-item-actions">
                      <Button
                        size="sm"
                        variant="ghost"
                        aria-label={`Edit note on ${anchor}`}
                        onClick={(event) => {
                          noteOpener.current = event.currentTarget;
                          setDraft({
                            id: note.id,
                            path: note.path,
                            side: note.side,
                            startLine: note.startLine,
                            endLine: note.endLine,
                            quoted: note.quoted,
                          });
                          setDraftBody(note.body);
                          setDraftError("");
                          setNotesError("");
                        }}
                      >
                        Edit
                      </Button>
                      <Button
                        size="sm"
                        variant="ghost"
                        aria-label={`Delete note on ${anchor}`}
                        onClick={(event) => void handleDeleteNote(note.id, event.currentTarget)}
                      >
                        Delete
                      </Button>
                    </div>
                  </li>
                );
              })}
            </ul>
          ) : null}
        </section>
      ) : null}
      {!error && metadata.length > 0 && <pre aria-label="File changes">{metadata.join("\n")}</pre>}
      {error ? (
        <p role="alert">{error}</p>
      ) : !content || (content.kind === "patch" && wide === undefined) ? (
        <p>Loading diff...</p>
      ) : content.kind === "patch" ? (
        <div
          className="git-diff-body"
          aria-label={wide ? "Side by side diff" : "Unified diff"}
          ref={body}
        />
      ) : content.kind === "conflicted" ? (
        <p role="alert">Conflict: edit the file to remove the markers, then stage.</p>
      ) : (
        <p>
          {content.kind === "empty"
            ? scope === "head"
              ? "No changes. It matches HEAD."
              : scope === "staged"
                ? "No staged changes. The index matches HEAD."
                : "No working tree changes. It matches the index."
            : content.kind === "binary"
              ? "Binary file."
              : "Diff exceeds the display limit."}
        </p>
      )}
      {diffNotes && sendPreview !== null ? (
        <SendNotesDialog
          noteCount={sendPreview.prepared.notes.length}
          formatted={sendPreview.prepared.payload}
          targets={sendPreview.targets}
          defaultHostLabel={defaultHostLabel}
          defaultProjectName={defaultProjectName ?? project}
          onSend={handleConfirmSend}
          onSent={(cleanupError) => {
            setSendPreview(null);
            setNotesError(cleanupError ?? "");
            void reloadNotes(project, Boolean(cleanupError));
          }}
          onClose={() => setSendPreview(null)}
        />
      ) : null}
    </section>
  );
}
