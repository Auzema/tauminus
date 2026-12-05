// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The editor: a view over the project's work area, not a tab (spec 11-R19).
// It renders the store's identity, dirty flag and save state; the text is in
// the CodeMirror view the store mounts into the body element.

import { useEffect, useRef, useState, useSyncExternalStore } from "react";

import type { AppShell } from "@/app/shell.ts";
import { Button, IconButton } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { ArrowLeft, ChevronRight, Close, Reveal, Warning } from "@/design/icons.tsx";
import { Pill, type PillTone } from "@/design/Pill.tsx";
import { SessionCommandError } from "@/ipc/sessions.ts";
import { displayChord } from "@/features/keymap/keymap.ts";

import type { EditorDoc, EditorSnapshot, EditorStore, Navigator } from "./editor-store.ts";
import { RangeControls } from "./RangeControls.tsx";
import { indentLabel } from "./languages.ts";
import "./editor.css";

/** "14:05": the local time of a save. */
function clock(at: number): string {
  return new Date(at).toTimeString().slice(0, 5);
}

/** The header's save state (spec 11-R14), or none before there is text. */
export function saveState(doc: EditorDoc): { tone: PillTone; text: string } | undefined {
  if (doc.body.kind !== "text") return undefined;
  if (doc.body.readOnly !== undefined) return { tone: "neutral", text: "Read-only" };
  if (doc.saving) return { tone: "busy", text: "Saving" };
  if (doc.error !== undefined) return { tone: "err", text: "Not saved" };
  if (doc.dirty) return { tone: "warn", text: "Unsaved" };
  return { tone: "ok", text: doc.savedAt === undefined ? "Saved" : `Saved ${clock(doc.savedAt)}` };
}

/** Control and format characters, such as bidi overrides, never reach the header. */
function plain(text: string): string {
  return text.replace(/[\p{Cc}\p{Cf}]/gu, "");
}

function lineEndingLabel(body: Extract<EditorDoc["body"], { kind: "text" }>): string | undefined {
  if (body.mixed) return "Mixed";
  return body.lineEnding?.toUpperCase();
}

/**
 * The project's open document over its work area, or nothing. While it shows,
 * focus that would go to the terminal under it goes to the document.
 */
export function EditorPane({
  store,
  projectId,
  shell,
  suspended = false,
}: {
  store: EditorStore;
  suspended?: boolean;
  projectId: string | undefined;
  shell: AppShell;
}) {
  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const doc = projectId === undefined ? undefined : snapshot.docs.get(projectId);
  const shown = suspended ? undefined : doc?.projectId;
  useEffect(() => {
    if (shown === undefined) return undefined;
    return shell.coverWorkArea(() => store.focus(shown));
  }, [shell, store, shown]);
  if (!doc) return null;
  return (
    <div hidden={suspended} inert={suspended}>
      <DocumentView
        key={doc.generation}
        doc={doc}
        store={store}
        shell={shell}
        asking={snapshot.asking?.projectId === doc.projectId ? snapshot.asking : undefined}
        navigator={snapshot.navigators.get(doc.projectId)}
      />
    </div>
  );
}

function DocumentView({
  doc,
  store,
  shell,
  asking,
  navigator,
}: {
  doc: EditorDoc;
  store: EditorStore;
  shell: AppShell;
  asking: EditorSnapshot["asking"];
  navigator: Navigator | undefined;
}) {
  const body = useRef<HTMLDivElement>(null);
  const preview = useRef<HTMLElement>(null);
  const [caret, setCaret] = useState({ line: 1, column: 1 });
  const ready = doc.body.kind === "text";
  const { projectId, path } = doc;
  useEffect(() => {
    const parent = body.current;
    if (!ready || !parent) return undefined;
    return store.attach(projectId, parent, setCaret, preview.current ?? undefined);
  }, [store, projectId, ready]);

  // Closing returns to the session the user was in.
  const leave = () => shell.focusActivePane();
  const close = () => {
    void store.close(projectId).then((closed) => {
      if (closed) leave();
    });
  };
  const answer = (choice: "keep" | "discard" | "save") => {
    void store.answer(choice).then((result) => {
      if (result === "closed") leave();
      // Back to the text once the question has gone and returned focus to its opener.
      else if (result === "kept") requestAnimationFrame(() => store.focus(projectId));
    });
  };
  const name = plain(path.slice(path.lastIndexOf("/") + 1));
  const crumbs = plain(path).split("/");
  const state = saveState(doc);
  const text = doc.body.kind === "text" ? doc.body : undefined;
  const editable = text !== undefined && text.readOnly === undefined;
  const chord = displayChord(shell.platform === "mac" ? "meta+s" : "ctrl+s", shell.platform);
  const next = asking?.next;
  const actions = store.metadataActions(doc);
  const [actionError, setActionError] = useState("");
  const [preparingPager, setPreparingPager] = useState(false);
  const openInTerminal = async () => {
    if (preparingPager) return;
    setPreparingPager(true);
    setActionError("");
    try {
      await actions.openInTerminal?.();
    } catch (error) {
      if (!(error instanceof SessionCommandError && error.code === "cancelled"))
        setActionError(
          error instanceof Error ? error.message : "Could not open the file in a terminal.",
        );
    } finally {
      setPreparingPager(false);
    }
  };

  return (
    <section className="tm-editor" aria-label={`Editor: ${plain(path)}`}>
      <header className="tm-editor-head">
        <IconButton
          size="sm"
          label="Back to terminal"
          data-tip="Back to terminal"
          icon={<ArrowLeft />}
          onClick={close}
        />
        <nav className="tm-editor-crumbs" aria-label="File location">
          <span>{plain(doc.host)}</span>
          <ChevronRight />
          <span>{plain(doc.projectName)}</span>
          {crumbs.map((part, i) => (
            // Parts repeat ("src/src"), so the index is part of the identity.
            // oxlint-disable-next-line react/no-array-index-key
            <span key={`${i}:${part}`} className="tm-editor-crumb">
              <ChevronRight />
              <span aria-current={i === crumbs.length - 1 ? "location" : undefined}>{part}</span>
            </span>
          ))}
        </nav>
        {state && (
          <span className="tm-editor-state">
            <Pill tone={state.tone}>{state.text}</Pill>
          </span>
        )}
        <span className="tm-editor-actions">
          <IconButton
            size="sm"
            label="Reveal in tree"
            data-tip="Reveal in tree"
            icon={<Reveal />}
            disabled={!navigator}
            reason="Show the Inspector to reveal the file"
            onClick={() => navigator?.reveal(path)}
          />
          {navigator?.changed.has(path) && (
            <Button size="sm" onClick={() => navigator.diff(path)}>
              View diff
            </Button>
          )}
          {editable && (
            <Button
              size="sm"
              variant="primary"
              kbd={chord}
              busy={doc.saving}
              disabled={!doc.dirty}
              reason="No unsaved changes"
              onClick={() => void store.save(projectId)}
            >
              Save
            </Button>
          )}
          <IconButton
            size="sm"
            label="Close"
            data-tip="Close and return to the terminal"
            icon={<Close />}
            onClick={close}
          />
        </span>
      </header>
      {text?.readOnly !== undefined && (
        <p className="tm-editor-banner" role="note">
          <Warning />
          {text.readOnly}
        </p>
      )}
      {doc.plainBecause !== undefined && (
        <p className="tm-editor-banner" role="note">
          <Warning />
          {doc.plainBecause}
        </p>
      )}
      {doc.error !== undefined && (
        <div className="tm-editor-banner tm-editor-banner-err" role="alert">
          <Warning />
          <span>{doc.error.replace(/\.$/u, "")}. Your edits are kept.</span>
          <Button size="sm" busy={doc.saving} onClick={() => void store.save(projectId)}>
            Retry
          </Button>
        </div>
      )}
      {doc.body.kind === "loading" && <output className="tm-editor-empty">Opening {name}…</output>}
      {doc.body.kind === "none" && (
        <div className="tm-editor-empty">
          <strong>{name}</strong>
          <p>{doc.body.reason}</p>
          {doc.body.entry && (
            <dl>
              <dt>Size</dt>
              <dd>{doc.body.entry.size?.toLocaleString() ?? "Unknown"} bytes</dd>
              <dt>Type</dt>
              <dd>{doc.body.metadata === "binary" ? "Binary file" : doc.body.entry.kind}</dd>
              <dt>Modified</dt>
              <dd>
                {doc.body.entry.modified == null
                  ? "Unknown"
                  : new Date(doc.body.entry.modified * 1000).toLocaleString()}
              </dd>
            </dl>
          )}
          {actions.download && (
            <Button
              onClick={() =>
                void actions
                  .download?.()
                  .catch((e: unknown) =>
                    setActionError(e instanceof Error ? e.message : "Download failed."),
                  )
              }
            >
              Download
            </Button>
          )}
          {actions.openInTerminal && (
            <Button
              busy={preparingPager}
              disabled={preparingPager}
              onClick={() => void openInTerminal()}
            >
              Open in terminal
            </Button>
          )}
          {actionError && <span role="alert">{actionError}</span>}
        </div>
      )}
      {doc.body.kind === "image" && <ImagePreview blob={doc.body.blob} name={name} />}
      {text?.rangeSize && (
        <RangeControls
          offset={text.rangeOffset ?? 0}
          displayedFrom={text.displayedFrom ?? 0}
          displayedTo={text.displayedTo ?? 0}
          size={text.rangeSize}
          source={body}
          projectId={projectId}
          store={store}
        />
      )}
      {text && (
        <div className="tm-editor-columns">
          <div ref={body} className="tm-editor-text" />
          {doc.path.match(/\.(md|markdown)$/iu) && !text.rangeSize && (
            <article className="tm-editor-preview" aria-label="Markdown preview" ref={preview} />
          )}
        </div>
      )}
      {text && (
        <footer className="tm-editor-status" aria-label="Editor status">
          <span>{doc.language.label}</span>
          <span>
            Ln {caret.line}, Col {caret.column}
          </span>
          <span>{indentLabel(text.indent)}</span>
          {text.encoding !== undefined && (
            <span>{text.bom ? `${text.encoding} with BOM` : text.encoding}</span>
          )}
          {lineEndingLabel(text) !== undefined && <span>{lineEndingLabel(text)}</span>}
        </footer>
      )}
      {asking && (
        <Dialog
          size="sm"
          title={`Unsaved changes in ${name}`}
          description={`${plain(doc.host)}: ${plain(path)}`}
          onClose={() => answer("keep")}
          footer={
            <>
              <Button data-autofocus onClick={() => answer("keep")}>
                Keep editing
              </Button>
              <Button variant="danger" onClick={() => answer("discard")}>
                Discard
              </Button>
              <Button variant="primary" busy={doc.saving} onClick={() => answer("save")}>
                Save and close
              </Button>
            </>
          }
        >
          <p>
            {next === undefined
              ? "Closing without saving drops your edits."
              : `Opening ${plain(next.slice(next.lastIndexOf("/") + 1))} without saving drops your edits.`}{" "}
            If saving fails, the editor stays open with your text.
          </p>
        </Dialog>
      )}
    </section>
  );
}

function ImagePreview({ blob, name }: { blob: Blob; name: string }) {
  const image = useRef<HTMLImageElement>(null);
  useEffect(() => {
    const url = URL.createObjectURL(blob);
    if (image.current) image.current.src = url;
    return () => URL.revokeObjectURL(url);
  }, [blob]);
  return (
    <div className="tm-editor-image">
      <img ref={image} alt={name} />
    </div>
  );
}
