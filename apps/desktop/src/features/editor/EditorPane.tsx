// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The editor: a view over the project's work area, not a tab (spec 11-R19).
// It renders the store's identity, dirty flag and save state; the text is in
// the CodeMirror view the store mounts into the body element.

import { FileIcon } from "@/design/FileIcon.tsx";
import {
  type ReactNode,
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import type { Workbench } from "@/app/workbench.ts";
import { Button, IconButton } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Field, TextInput } from "@/design/Field.tsx";
import {
  ChevronRight,
  Close,
  Copy,
  Download,
  Eye,
  FileText,
  Locked,
  Reveal,
  SendTo,
  Server,
  ShowDiff,
  SourceView,
  SplitPane,
  TerminalMark,
  Warning,
  WrapLines,
} from "@/design/icons.tsx";
import type { PillTone } from "@/design/Pill.tsx";
import { SessionCommandError } from "@/ipc/sessions.ts";
import { displayChord } from "@/features/keymap/keymap.ts";

import {
  type DocumentView as ViewMode,
  type EditorDoc,
  type EditorSnapshot,
  type EditorStore,
  type Navigator,
  overwriteReady,
  previewKind,
  saveFailed,
  softWraps,
} from "./editor-store.ts";
import { PdfPreview } from "./PdfPreview.tsx";
import { RangeControls } from "./RangeControls.tsx";
import { effectiveIndent, indentLabel } from "./languages.ts";
import { savePill } from "./save-state.ts";
import { binaryKind, saveErrorCause } from "./file-kind.ts";
import "./editor.css";

/** The header's save state (spec 11-R14), or none before there is text. */
function saveState(doc: EditorDoc): { tone: PillTone; text: string } | undefined {
  if (doc.body.kind !== "text") return undefined;
  return savePill({
    readOnly: doc.body.readOnly !== undefined,
    dirty: doc.dirty,
    saving: doc.saving,
    savedAt: doc.savedAt,
    failed: saveFailed(doc),
  });
}

/** Control and format characters, such as bidi overrides, never reach the header. */
function plain(text: string): string {
  return text.replace(/[\p{Cc}\p{Cf}]/gu, "");
}

/** The same safe basename for the document and its enclosing phone screen. */
export function editorFileName(path: string): string {
  return plain(path.slice(path.lastIndexOf("/") + 1));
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
  phoneFiles = false,
}: {
  store: EditorStore;
  suspended?: boolean;
  phoneFiles?: boolean;
  projectId: string | undefined;
  shell: Workbench;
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
        phoneFiles={phoneFiles}
        doc={doc}
        store={store}
        shell={shell}
        asking={snapshot.asking?.projectId === doc.projectId ? snapshot.asking : undefined}
        navigator={snapshot.navigators.get(doc.projectId)}
        wrap={snapshot.wrap}
        wrapChosen={snapshot.wrapChosen}
        indentWidth={snapshot.indentWidth}
        views={snapshot.views}
      />
    </div>
  );
}

function DocumentView({
  phoneFiles,
  doc,
  store,
  shell,
  asking,
  navigator,
  wrap: wrapSetting,
  wrapChosen,
  indentWidth,
  views,
}: {
  phoneFiles: boolean;
  doc: EditorDoc;
  store: EditorStore;
  shell: Workbench;
  asking: EditorSnapshot["asking"];
  navigator: Navigator | undefined;
  wrap: boolean;
  wrapChosen: boolean;
  indentWidth: number | undefined;
  views: EditorSnapshot["views"];
}) {
  const body = useRef<HTMLDivElement>(null);
  const preview = useRef<HTMLElement>(null);
  const comparison = useRef<HTMLElement>(null);
  const caret = useRef<HTMLSpanElement>(null);
  const ready = doc.body.kind === "text";
  const { projectId, path, comparing, compareRound } = doc;
  // Markdown shows as source, split or preview; a file shown in ranges has no preview.
  // Save as can change it without a new document, so the attach below reads it.
  const kind =
    doc.body.kind === "text" && doc.body.rangeSize === undefined ? previewKind(path) : undefined;
  useEffect(() => {
    const parent = body.current;
    const position = caret.current;
    if (!ready || !parent || !position) return undefined;
    // Replacing this text node invalidates the shell's :has() styles on each cursor move.
    const caretText = position.firstChild ?? position.appendChild(document.createTextNode(""));
    return store.attach(
      projectId,
      parent,
      ({ line, column }) => {
        const label = `Ln ${line}, Col ${column}`;
        if (caretText.nodeValue !== label) caretText.nodeValue = label;
      },
      kind === "markdown" ? (preview.current ?? undefined) : undefined,
      phoneFiles,
    );
  }, [store, projectId, ready, phoneFiles, kind]);
  // Alt+Z from the preview too; the text has it in its own keymap.
  const previewRef = useCallback(
    (element: HTMLElement | null) => {
      preview.current = element;
      if (!element) return undefined;
      const key = (event: KeyboardEvent) => {
        if (event.altKey && !event.ctrlKey && !event.metaKey && event.code === "KeyZ") {
          event.preventDefault();
          store.toggleWrap(projectId);
        }
      };
      element.addEventListener("keydown", key);
      return () => {
        element.removeEventListener("keydown", key);
        preview.current = null;
      };
    },
    [store, projectId],
  );
  useEffect(() => {
    const parent = comparison.current;
    if (!comparing || !parent) return undefined;
    let detach: (() => void) | undefined;
    let gone = false;
    // A newer conflict counts a round: Compare reads the file again.
    void store.compare(projectId, parent, compareRound).then((destroy) => {
      if (gone) destroy();
      else detach = destroy;
    });
    return () => {
      gone = true;
      detach?.();
    };
  }, [store, projectId, comparing, compareRound]);

  // Closing returns to the session the user was in.
  const leave = () => {
    if (!phoneFiles) shell.focusActivePane();
  };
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
  const name = editorFileName(path);
  const crumbs = plain(path).split("/");
  const state = saveState(doc);
  const text = doc.body.kind === "text" ? doc.body : undefined;
  const editable = text !== undefined && text.readOnly === undefined;
  // A file shown in ranges (over 10 MiB) has no whole text to save anywhere.
  const copyable = text !== undefined && text.rangeSize === undefined;
  const chord = displayChord(shell.platform === "mac" ? "meta+s" : "ctrl+s", shell.platform);
  const undo = displayChord(shell.platform === "mac" ? "meta+z" : "ctrl+z", shell.platform);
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
  const host = plain(doc.host);
  const view: ViewMode = kind ? views[kind] : "source";
  const wrap = softWraps({ wrap: wrapSetting, wrapChosen }, view);
  const wrapChord = displayChord("alt+z", shell.platform);
  const saveAs = (
    <Button size="sm" onClick={() => store.openSaveAs(projectId)}>
      Save as…
    </Button>
  );

  return (
    <section className="tm-editor" aria-label={`Editor: ${plain(path)}`}>
      <header className="tm-editor-head">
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
          <span
            className="tm-editor-state"
            data-tone={state.tone}
            data-tip={doc.autoSave === true && state.tone === "ok" ? "Auto save is on" : undefined}
          >
            {state.tone === "neutral" ? (
              <Locked aria-hidden />
            ) : state.tone === "err" ? (
              <Warning aria-hidden />
            ) : (
              <span className="tm-editor-state-dot" aria-hidden="true" />
            )}
            <span>{state.text}</span>
          </span>
        )}
        <span className="tm-editor-actions">
          {navigator?.changed.has(path) && (
            <Button
              size="sm"
              className="tm-editor-diff"
              icon={<ShowDiff aria-hidden />}
              onClick={() => navigator.diff(path)}
            >
              View diff
            </Button>
          )}
          {kind && <ViewSwitch view={view} change={(chosen) => store.setView(kind, chosen)} />}
          {text && (
            <IconButton
              size="sm"
              label="Word wrap"
              data-tip={wrap ? "Word wrap is on" : "Word wrap is off"}
              kbd={wrapChord}
              pressed={wrap}
              icon={<WrapLines />}
              onClick={() => store.toggleWrap(projectId)}
            />
          )}
          <span className="tm-editor-sep" aria-hidden="true" />
          <IconButton
            size="sm"
            label="Reveal in tree"
            data-tip="Reveal in tree"
            icon={<Reveal />}
            disabled={!navigator}
            reason="Show the Inspector to reveal the file"
            onClick={() => navigator?.reveal(path)}
          />
          <IconButton
            size="sm"
            label="Send path to agent"
            data-tip="Send this file's path to an agent"
            icon={<SendTo />}
            onClick={() => shell.agentContext.showAgentPath(projectId, path)}
          />
          {editable && doc.autoSave !== true && (
            // On a host the list does not know, or after a failed save, the
            // button says that saving is by hand (ADR 0041). Filled only
            // while there is something to save.
            <Button
              size="sm"
              variant={doc.dirty ? "primary" : "ghost"}
              className="tm-editor-save"
              kbd={chord}
              busy={doc.saving}
              disabled={!doc.dirty}
              reason="No unsaved changes"
              data-tip={doc.dirty ? doc.manual : undefined}
              onClick={() => void store.save(projectId)}
            >
              {doc.manual === undefined ? "Save" : "Manual save"}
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
        <div className="tm-editor-banner" role="note">
          <Warning />
          <span>{text.readOnly}</span>
          {copyable && saveAs}
        </div>
      )}
      {doc.plainBecause !== undefined && (
        <p className="tm-editor-banner" role="note">
          <Warning />
          {doc.plainBecause}
        </p>
      )}
      {doc.error !== undefined && (
        // Two lines, as the reference has: what failed, then why, without
        // the path the error repeats; the whole error stays in the tooltip.
        <div
          className="tm-editor-banner tm-editor-banner-err tm-editor-save-err"
          role="alert"
          title={doc.error}
        >
          <Warning />
          <span className="tm-editor-err-text">
            <strong>Couldn&apos;t save {name}</strong>
            <span>{saveErrorCause(doc.error)}. Your edits are kept.</span>
          </span>
          <Button size="sm" busy={doc.saving} onClick={() => void store.save(projectId)}>
            Retry
          </Button>
          {saveAs}
        </div>
      )}
      {doc.conflict !== undefined && (
        <div className="tm-editor-banner tm-editor-banner-err" role="alert">
          <Warning />
          <span>
            {name} changed on {host} since it was opened or last saved. Your edits are kept.
          </span>
          {doc.resolving !== true && (
            <Button size="sm" onClick={() => store.setResolving(projectId, true)}>
              Resolve…
            </Button>
          )}
        </div>
      )}
      {doc.gone === true && (
        <div className="tm-editor-banner tm-editor-banner-err" role="alert">
          <Warning />
          <span>
            The file is gone from {host}. Recreate it, or Save as a new path. Your edits are kept.
          </span>
          <Button size="sm" busy={doc.saving} onClick={() => void store.recreate(projectId)}>
            Recreate
          </Button>
          {saveAs}
        </div>
      )}
      {doc.saveAsDraft && copyable && (
        <SaveAsField
          key={path}
          value={doc.saveAsDraft.name ?? name}
          error={doc.saveAsDraft.error}
          busy={doc.saving}
          change={(value) => store.setSaveAsName(projectId, value)}
          save={(value) => store.saveAs(projectId, value)}
          cancel={() => {
            store.closeSaveAs(projectId);
            requestAnimationFrame(() => store.focus(projectId));
          }}
        />
      )}
      {doc.body.kind === "loading" && <output className="tm-editor-empty">Opening {name}…</output>}
      {doc.body.kind === "none" && (
        // A file the editor cannot show, as the reference has it: centred
        // icon, name and kind, one line of why, then what to do instead.
        <div className="tm-editor-nopreview">
          <div
            className="tm-editor-nopreview-card"
            role="note"
            aria-label={`${name}, ${kindOf(doc.body, name)}. ${doc.body.reason}`}
          >
            <span className="tm-editor-nopreview-icon" aria-hidden="true">
              <FileIcon name={name} />
            </span>
            <strong>{name}</strong>
            <span className="tm-editor-nopreview-kind">
              {kindOf(doc.body, name)}
              {doc.body.entry?.size != null && ` · ${doc.body.entry.size.toLocaleString()} bytes`}
            </span>
            <p>{doc.body.reason}</p>
            <span className="tm-editor-nopreview-actions">
              {actions.openInTerminal && (
                <Button
                  variant="primary"
                  size="sm"
                  busy={preparingPager}
                  disabled={preparingPager}
                  icon={<TerminalMark />}
                  onClick={() => void openInTerminal()}
                >
                  Open in terminal
                </Button>
              )}
              {actions.download && (
                <Button
                  size="sm"
                  icon={<Download />}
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
              <Button
                size="sm"
                icon={<Copy />}
                onClick={() => shell.terminalTools.copyText(store.absolutePath(doc))}
              >
                Copy path
              </Button>
            </span>
            {actionError && <span role="alert">{actionError}</span>}
          </div>
        </div>
      )}
      {doc.body.kind === "pdf" && (
        <PdfPreview key={doc.generation} bytes={doc.body.bytes} name={name} />
      )}
      {doc.body.kind === "image" && (
        <ImagePreview key={doc.generation} blob={doc.body.blob} name={name} />
      )}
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
        <div className="tm-editor-columns" data-view={view}>
          <div ref={body} className="tm-editor-text" />
          {kind === "markdown" && (
            <article
              className="tm-editor-preview"
              aria-label="Markdown preview"
              ref={previewRef}
              // Reachable by keyboard, so it scrolls with the arrow keys.
              // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex
              tabIndex={0}
            />
          )}
        </div>
      )}
      {text && (
        <footer className="tm-editor-status" aria-label="Editor status">
          <span>{doc.language.label}</span>
          <span ref={caret} />
          <span>{indentLabel(effectiveIndent(text.detectedIndent, indentWidth))}</span>
          {text.encoding !== undefined && (
            <span>{text.bom ? `${text.encoding} with BOM` : text.encoding}</span>
          )}
          {lineEndingLabel(text) !== undefined && <span>{lineEndingLabel(text)}</span>}
          {doc.manual !== undefined && <span>{doc.manual}</span>}
        </footer>
      )}
      {doc.conflict !== undefined && doc.resolving === true && !asking && (
        <Dialog
          size={comparing === true ? "lg" : "md"}
          title={`${name} changed on ${host}`}
          description={`${host}: ${plain(path)}`}
          destructive
          onClose={() => {
            store.setResolving(projectId, false);
            requestAnimationFrame(() => store.focus(projectId));
          }}
          footer={
            <>
              <Button
                data-autofocus
                onClick={() => {
                  store.setResolving(projectId, false);
                  requestAnimationFrame(() => store.focus(projectId));
                }}
              >
                Keep editing
              </Button>
              <Button
                aria-pressed={comparing === true}
                onClick={() => store.setComparing(projectId, comparing !== true)}
              >
                Compare
              </Button>
              <Button onClick={() => void store.reload(projectId)}>Reload</Button>
              <Button
                variant="danger"
                busy={doc.saving}
                disabled={!overwriteReady(doc)}
                reason="Compare is reading the file as it is now"
                onClick={() => void store.overwrite(projectId)}
              >
                Overwrite
              </Button>
            </>
          }
        >
          <p>
            It changed since it was opened or last saved. Your edits are kept until you choose.
            Reload replaces them with the file, and {undo} brings them back. Overwrite writes them
            over the file as it is now.
          </p>
          {comparing === true && (
            <section
              ref={comparison}
              className="tm-editor-compare"
              aria-label={`Compare: ${name} on ${host} (left) and your edits (right)`}
            />
          )}
        </Dialog>
      )}
      {asking && (
        <Dialog
          size="confirmation"
          className="editor-unsaved"
          title="Save changes?"
          label={`Unsaved changes in ${name}`}
          icon={<FileText />}
          // Where the edits are: the host, then the file, with its folder when nested.
          description={
            <span className="editor-unsaved-where">
              <Server className="size-3.5 shrink-0" aria-hidden />
              <span className="editor-unsaved-host" title={plain(doc.host)}>
                {plain(doc.host)}
              </span>
              <ChevronRight className="size-3 shrink-0 text-faint" aria-hidden />
              <span className="font-mono text-foreground">{plain(path)}</span>
            </span>
          }
          onClose={() => answer("keep")}
          {...(asking.fromPreviewClick && {
            onOpenerDoubleClick: () => store.keepPendingTab(projectId),
          })}
          footer={
            <>
              <Button variant="ghost" className="editor-discard" onClick={() => answer("discard")}>
                Discard
              </Button>
              <Button data-autofocus onClick={() => answer("keep")}>
                Keep editing
              </Button>
              <Button variant="primary" busy={doc.saving} onClick={() => answer("save")}>
                Save and close
              </Button>
            </>
          }
        >
          <p className="editor-unsaved-warn">
            <Warning className="size-4 shrink-0" aria-hidden />
            {next === undefined
              ? "Closing without saving drops your edits."
              : `Opening ${plain(next.slice(next.lastIndexOf("/") + 1))} without saving drops your edits.`}
          </p>
        </Dialog>
      )}
    </section>
  );
}

const VIEWS: readonly { view: ViewMode; label: string; tip: string; icon: ReactNode }[] = [
  { view: "source", label: "Source", tip: "Source only", icon: <SourceView /> },
  { view: "split", label: "Split", tip: "Source and preview side by side", icon: <SplitPane /> },
  { view: "preview", label: "Preview", tip: "Preview only", icon: <Eye /> },
];

/**
 * Source, Split or Preview, as VS Code's preview toggle and JetBrains'
 * editor and preview buttons: a segmented group of icons, one pressed.
 */
function ViewSwitch({ view, change }: { view: ViewMode; change: (view: ViewMode) => void }) {
  return (
    <span className="tm-editor-views">
      {VIEWS.map((v) => (
        <button
          key={v.view}
          type="button"
          aria-pressed={view === v.view}
          aria-label={v.label}
          data-tip={v.tip}
          className="tm-editor-view"
          onClick={() => change(v.view)}
        >
          {v.icon}
        </button>
      ))}
    </span>
  );
}

function ImagePreview({ blob, name }: { blob: Blob; name: string }) {
  const image = useRef<HTMLImageElement>(null);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    const url = URL.createObjectURL(blob);
    if (image.current) image.current.src = url;
    return () => URL.revokeObjectURL(url);
  }, [blob]);
  if (failed)
    return (
      <p role="alert" className="tm-editor-empty">
        This image could not be opened.
      </p>
    );
  return (
    <div className="tm-editor-image">
      <img ref={image} alt={name} onError={() => setFailed(true)} />
    </div>
  );
}

/** Save as: a new name beside the file. Enter saves, Escape goes back to the text. */
function SaveAsField({
  value,
  error,
  change,
  busy,
  save,
  cancel,
}: {
  value: string;
  error: string | undefined;
  change: (value: string) => void;
  busy: boolean;
  save: (name: string) => Promise<string | undefined>;
  cancel: () => void;
}) {
  return (
    <form
      className="tm-editor-banner tm-editor-saveas"
      aria-label="Save as"
      onSubmit={(event) => {
        event.preventDefault();
        if (!busy) void save(value);
      }}
    >
      <Field label="Save as name" error={error} hint="A new file in the same folder.">
        {(control) => (
          <TextInput
            {...control}
            // oxlint-disable-next-line jsx-a11y/no-autofocus -- the field opens on the user's own Save as
            autoFocus
            value={value}
            readOnly={busy}
            spellCheck={false}
            onChange={(event) => change(event.target.value)}
            onKeyDown={(event) => {
              if (event.key !== "Escape") return;
              event.preventDefault();
              event.stopPropagation();
              if (!busy) cancel();
            }}
          />
        )}
      </Field>
      <Button size="sm" variant="primary" type="submit" busy={busy}>
        Save
      </Button>
      <Button size="sm" disabled={busy} onClick={cancel}>
        Cancel
      </Button>
    </form>
  );
}

/** The kind line under a file the editor cannot show. */
function kindOf(body: Extract<EditorDoc["body"], { kind: "none" }>, name: string): string {
  switch (body.metadata) {
    case "binary":
      return binaryKind(name);
    case "privateKey":
      return "Private key";
    case "tooLarge":
      return "Large file";
    case "notRegularFile":
      return "Special file";
    default:
      return body.entry?.kind === "dir" ? "Folder" : "File";
  }
}
