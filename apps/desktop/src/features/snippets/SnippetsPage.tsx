// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useDialogBack, type DialogBackRef } from "@/design/dialog-back.ts";
import { startupChoice } from "@/ipc/snippets.ts";
import {
  type ReactNode,
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import type { Workbench } from "@/app/workbench.ts";
import type { SnippetTarget } from "@/app/window-state.ts";
import { GuardQuestion } from "@/features/terminal/GuardQuestion.tsx";
import type { GuardRequest } from "@/features/terminal/command-guard.ts";
import type { HostView, SnippetView } from "@/ipc/index.ts";
import { SnippetEditor } from "./SnippetEditor.tsx";
import { SnippetHostTargets } from "./SnippetHostTargets.tsx";
import { SnippetForm } from "./SnippetForm.tsx";
import { byFolder, editableInput, type SnippetsStore } from "./snippets-store.ts";
import { Button, IconButton } from "@/design/Button.tsx";
import {
  ArrowDown,
  Folder,
  Pencil,
  Play,
  Plus,
  ScrollMark,
  Search,
  TerminalMark,
  Trash,
} from "@/design/icons.tsx";
import "./term-tools.css";

type Choice = {
  snippet: SnippetView;
  mode: "Run" | "Paste" | "Run on sessions";
  targets: SnippetTarget[];
};
type Outcome = { outcome: "sent" | "skipped" | "declined"; reason: string; confirmId?: number };
type Question = {
  id: number;
  request: GuardRequest;
  target: SnippetTarget;
  resolve: (answer: boolean) => void;
};
const keyOf = (target: SnippetTarget) => JSON.stringify([target.pane, target.session]);

export function SnippetsPage({
  shell,
  store,
  host,
  onOpen,
  onDirty,
  backRef,
  onEditing,
  onSaving,
  leave,
  initial,
}: {
  shell: Workbench;
  store: SnippetsStore;
  host: HostView | undefined;
  onOpen: () => Promise<void>;
  onDirty: (dirty: boolean) => void;
  backRef?: DialogBackRef;
  onEditing: (editing: boolean) => void;
  onSaving: (saving: boolean) => void;
  leave: (then: () => void) => void;
  initial?: { id: string; target: SnippetTarget } | undefined;
}) {
  const library = useSyncExternalStore(store.subscribe, store.getSnapshot);
  useSyncExternalStore(shell.workspace.subscribe, shell.workspace.getSnapshot);
  const hosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const { hostLinks } = useSyncExternalStore(shell.subscribe, shell.getState);
  const targets = shell.terminalTools.snippetTargets();
  const own = targets.filter((t) => t.host === (host?.id ?? null));
  const implicit = own.filter((target) => target.serialPort === undefined);
  const defaultTarget =
    implicit.find((t) => t.pane === shell.workspace.activeTab?.focused) ?? implicit[0];
  const name = host?.label ?? "This computer";
  const [query, setQuery] = useState("");
  const [deleting, setDeleting] = useState<SnippetView>();
  const [editor, setEditor] = useState<SnippetView | "new">();
  const [choice, setChoice] = useState<Choice>();
  const [includeOthers, setIncludeOthers] = useState(false);
  const [message, setMessage] = useState("");
  const [running, setRunning] = useState(false);
  const [changingStartup, setChangingStartup] = useState(false);
  const [draft, setDraft] = useState<{ target: SnippetTarget; text: string }>();
  const [questions, setQuestions] = useState<Question[]>([]);
  useEffect(() => {
    onEditing(!!editor);
    return () => onEditing(false);
  }, [editor, onEditing]);
  const pendingQuestions = useRef(new Set<Question>());
  const lastQuestion = useRef(0);
  const generation = useRef(0);
  const invalidate = useCallback(() => {
    generation.current++;
  }, []);
  const [results, setResults] = useState<{ target: SnippetTarget; result?: Outcome }[]>([]);
  const [initialChoice, setInitialChoice] = useState(initial);
  useEffect(() => {
    if (!store.getSnapshot().loaded) void store.load();
  }, [store]);
  useEffect(() => {
    const pending = pendingQuestions.current;
    return () => {
      invalidate();
      for (const question of pending) question.resolve(false);
      pending.clear();
      onDirty(false);
    };
  }, [onDirty, invalidate]);
  if (initialChoice && library.loaded) {
    const snippet = store.find(initialChoice.id);
    setInitialChoice(undefined);
    if (snippet) setChoice({ snippet, mode: "Run", targets: [initialChoice.target] });
  }
  const ask = (request: GuardRequest, target: SnippetTarget, epoch: number): Promise<boolean> => {
    if (epoch !== generation.current) return Promise.resolve(false);
    return new Promise((resolve) => {
      const question = { id: ++lastQuestion.current, request, target, resolve };
      pendingQuestions.current.add(question);
      setQuestions((q) => [...q, question]);
    });
  };
  const answer = (question: Question, accepted: boolean) => {
    pendingQuestions.current.delete(question);
    setQuestions((q) => q.filter((item) => item !== question));
    question.resolve(accepted);
  };
  const send = async (selected: SnippetTarget[], text: string, paste: boolean, epoch: number) => {
    const valid = () => epoch === generation.current;
    if (!valid()) return;
    setResults(selected.map((target) => ({ target })));
    await Promise.all(
      selected.map((target) =>
        shell.terminalTools.sendSnippet(
          target,
          text,
          paste,
          (request) => ask(request, target, epoch),
          (result) => {
            if (valid())
              setResults((rows) =>
                rows.map((row) => (keyOf(row.target) === keyOf(target) ? { target, result } : row)),
              );
          },
          valid,
        ),
      ),
    );
  };
  const perform = async (picked: Choice, values: Record<string, string>) => {
    if (running || picked.targets.length === 0 || picked.targets.length > 16) return;
    const epoch = ++generation.current;
    setRunning(true);
    setMessage("");
    setResults([]);
    try {
      const command = await store.client.command(picked.snippet.id, values, picked.snippet.body);
      if (epoch !== generation.current) return;
      const paste = picked.mode === "Paste";
      const text = paste ? command.replace(/\r$/u, "") : command;
      setChoice(undefined);
      if (paste && !editableInput(text)) {
        setDraft({ target: picked.targets[0]!, text: text.replaceAll("\r", "\n") });
      } else {
        await send(picked.targets, text, paste, epoch);
      }
    } catch (error) {
      if (epoch === generation.current)
        setMessage(error instanceof Error ? error.message : String(error));
    } finally {
      if (epoch === generation.current) setRunning(false);
    }
  };
  const choose = (snippet: SnippetView, mode: Choice["mode"]) => {
    if (running) return;
    const picked = { snippet, mode, targets: defaultTarget ? [defaultTarget] : [] };
    setIncludeOthers(false);
    setDraft(undefined);
    setMessage("");
    if (mode === "Run on sessions" || snippet.variables.length) setChoice(picked);
    else void perform(picked, {});
  };
  const closeEditor = () => {
    setEditor(undefined);
    onDirty(false);
  };
  const needle = query.trim().toLowerCase();
  const filtered = library.snippets.filter((s) =>
    [s.name, s.folder, s.description, s.body].some((value) =>
      value?.toLowerCase().includes(needle),
    ),
  );
  useDialogBack(
    backRef,
    editor
      ? () => leave(closeEditor)
      : choice
        ? () => {
            invalidate();
            setRunning(false);
            setChoice(undefined);
          }
        : draft
          ? () => setDraft(undefined)
          : deleting
            ? () => setDeleting(undefined)
            : undefined,
  );
  const byHost = new Map<string | null, SnippetTarget[]>();
  if (choice?.mode === "Run on sessions") {
    for (const target of includeOthers ? targets : own) {
      const group = byHost.get(target.host);
      if (group) group.push(target);
      else byHost.set(target.host, [target]);
    }
  }
  const singleTarget =
    draft?.target ??
    (choice ? (choice.mode === "Run on sessions" ? undefined : choice.targets[0]) : defaultTarget);
  const blocked = !!deleting || running || !!editor || !!choice || !!draft || changingStartup;
  return (
    <div className="tm-tt" role="tabpanel" aria-label="Snippets">
      {library.error && (
        <p role="alert" className="tm-tt-error">
          {library.error}
        </p>
      )}
      {message && (
        <p role="alert" className="tm-tt-error">
          {message}
        </p>
      )}
      {!defaultTarget && !singleTarget && (
        <div className="tm-tt-empty">
          <TerminalMark />
          <p>No terminal open on {name}.</p>
          <Button variant="primary" icon={<Plus />} onClick={() => void onOpen()}>
            Open terminal on {name}
          </Button>
        </div>
      )}
      <div className="tm-tt-bar">
        <span className="tm-tt-search">
          <Search />
          <input
            className="tm-input"
            type="search"
            aria-label="Search snippets"
            placeholder="Search snippets"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
          />
        </span>
        <Button
          variant="primary"
          icon={<Plus />}
          disabled={blocked}
          onClick={() => setEditor("new")}
        >
          New snippet
        </Button>
      </div>
      {singleTarget && (
        <p className="tm-tt-hint">
          <TerminalMark />
          <span>
            Run and Paste use {singleTarget.label}
            {singleTarget.project && <> in {singleTarget.project}</>} (pane {singleTarget.pane}).
          </span>
        </p>
      )}
      {deleting && (
        <section className="tm-tt-box" aria-label="Delete snippet">
          <p>
            Delete <strong>{deleting.name}</strong> from the library?
          </p>
          <div className="tm-tt-acts">
            <Button size="sm" onClick={() => setDeleting(undefined)}>
              Cancel
            </Button>
            <Button
              size="sm"
              variant="danger"
              icon={<Trash />}
              onClick={() => {
                const snippet = deleting;
                setDeleting(undefined);
                void store.remove(snippet.id);
              }}
            >
              Delete snippet
            </Button>
          </div>
        </section>
      )}
      {editor && (
        <SnippetEditor
          key={editor === "new" ? "new" : editor.id}
          snippet={editor === "new" ? undefined : editor}
          folders={byFolder(library.snippets).flatMap((f) => (f.name ? [f.name] : []))}
          onCancel={() => leave(closeEditor)}
          onDirty={() => onDirty(true)}
          onSave={async (input) => {
            onSaving(true);
            try {
              if (await store.save(input)) closeEditor();
            } finally {
              onSaving(false);
            }
          }}
        />
      )}
      {choice && (
        <section className="tm-tt-box" aria-label={choice.snippet.name}>
          <h3>{choice.snippet.name}</h3>
          {choice.mode === "Run on sessions" && (
            <fieldset className="tm-tt-box" disabled={running}>
              <legend>Choose up to 16 open sessions</legend>
              <label className="tm-tt-check">
                <input
                  type="checkbox"
                  className="tm-checkbox"
                  checked={includeOthers}
                  onChange={(e) => {
                    setIncludeOthers(e.target.checked);
                    if (!e.target.checked)
                      setChoice({
                        ...choice,
                        targets: choice.targets.filter((t) => t.host === (host?.id ?? null)),
                      });
                  }}
                />{" "}
                Include other hosts
              </label>
              {Array.from(byHost, ([id, group]) => (
                <SnippetHostTargets
                  key={JSON.stringify(id)}
                  shell={shell}
                  hostId={id}
                  host={hosts.view.hosts.find((item) => item.id === id)}
                  link={id === null ? undefined : hostLinks.get(id)}
                  targets={group}
                  selected={choice.targets}
                  onChange={(selected) => setChoice({ ...choice, targets: selected })}
                />
              ))}
            </fieldset>
          )}
          <SnippetForm
            key={choice.snippet.id}
            snippet={choice.snippet}
            action={choice.mode}
            disabled={!choice.targets.length}
            pending={running}
            onApply={(values) => void perform(choice, values)}
            onCancel={() => {
              invalidate();
              setRunning(false);
              setChoice(undefined);
            }}
          />
        </section>
      )}
      {draft && (
        <div className="tm-tt-box">
          <label className="grid gap-1 text-xs text-muted">
            Edit to one line before pasting
            <textarea
              className="tm-input tm-textarea tm-tt-code"
              value={draft.text}
              onChange={(e) => setDraft({ ...draft, text: e.target.value })}
            />
          </label>
          <div className="tm-tt-acts">
            <Button size="sm" onClick={() => setDraft(undefined)}>
              Cancel
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={!editableInput(draft.text)}
              onClick={() => {
                const epoch = ++generation.current;
                setRunning(true);
                setDraft(undefined);
                void send([draft.target], draft.text, true, epoch).finally(() => {
                  if (epoch === generation.current) setRunning(false);
                });
              }}
            >
              Paste on input line
            </Button>
          </div>
        </div>
      )}
      {library.loaded && !filtered.length && !editor && (
        <div className="tm-tt-empty">
          <ScrollMark />
          <p>{library.snippets.length ? "No matching snippets." : "No snippets yet."}</p>
        </div>
      )}
      {byFolder(filtered).map((folder) => (
        <section
          key={folder.name ?? ""}
          className="tm-tt-folder"
          aria-label={folder.name ?? "Unfiled"}
        >
          {folder.name && (
            <h3>
              <Folder />
              {folder.name}
            </h3>
          )}
          <ul className="tm-tt-rows">
            {folder.snippets.map((s) => (
              <li key={s.id}>
                <span className="tm-tt-main">
                  <strong>{s.name}</strong>
                  {s.description && <small>{s.description}</small>}
                  <code className="tm-tt-code" data-tip={s.body.slice(0, 400)}>
                    {s.body.slice(0, 200)}
                  </code>
                </span>
                <div className="tm-tt-acts">
                  <Act
                    icon={<Play />}
                    disabled={blocked || results.length > 0 || !defaultTarget}
                    onClick={() => choose(s, "Run")}
                  >
                    Run on {name}
                  </Act>
                  <Act
                    variant="ghost"
                    icon={<ArrowDown />}
                    disabled={blocked || results.length > 0 || !defaultTarget}
                    onClick={() => choose(s, "Paste")}
                  >
                    Paste
                  </Act>
                  <Act
                    variant="ghost"
                    icon={<TerminalMark />}
                    disabled={blocked || results.length > 0 || !targets.length}
                    onClick={() => choose(s, "Run on sessions")}
                  >
                    Run on sessions
                  </Act>
                  <IconButton
                    size="sm"
                    label={"Edit " + s.name}
                    icon={<Pencil />}
                    disabled={blocked}
                    onClick={() => setEditor(s)}
                  />
                  <IconButton
                    size="sm"
                    variant="danger"
                    label={"Delete " + s.name}
                    icon={<Trash />}
                    disabled={blocked}
                    onClick={() => setDeleting(s)}
                  />
                  {host && (
                    <label className="tm-tt-check">
                      <input
                        type="checkbox"
                        className="tm-checkbox"
                        checked={
                          host.startup.includes(s.startup_ref ?? s.id) ||
                          host.startup.includes(s.id)
                        }
                        disabled={
                          blocked || (!startupChoice(s, host.startup) && host.startup.length >= 8)
                        }
                        onChange={(e) => {
                          setChangingStartup(true);
                          void shell.hosts
                            .setStartupSnippet(host.id, s.startup_ref ?? s.id, e.target.checked)
                            .catch((error: unknown) =>
                              setMessage(error instanceof Error ? error.message : String(error)),
                            )
                            .finally(() => setChangingStartup(false));
                        }}
                      />{" "}
                      On startup for {name}
                    </label>
                  )}
                </div>
              </li>
            ))}
          </ul>
        </section>
      ))}
      {!!results.length && (
        <section className="tm-tt-box" aria-label="Snippet results" aria-live="polite">
          <h3>Results per session</h3>
          <ul>
            {results.map(({ target, result }) => (
              <li key={keyOf(target)}>
                {target.label} (pane {target.pane}): {result?.outcome ?? "pending"} {result?.reason}
                {result?.confirmId !== undefined && (
                  <Button
                    size="sm"
                    variant="primary"
                    onClick={() =>
                      void shell.terminalInput.automaticInput.confirm(result.confirmId!)
                    }
                  >
                    Confirm and send
                  </Button>
                )}
              </li>
            ))}
          </ul>
          <Button
            size="sm"
            disabled={running}
            onClick={() => {
              generation.current++;
              setResults([]);
            }}
          >
            Close results
          </Button>
        </section>
      )}
      {questions[0] && (
        <GuardQuestion
          key={questions[0].id}
          request={questions[0].request}
          tab={questions[0].target.label}
          project={questions[0].target.project}
          onAnswer={(ok) => answer(questions[0]!, ok)}
        />
      )}
    </div>
  );
}

/**
 * A row action. A native button, so `disabled` stops it outright while a
 * run is pending (the design Button only marks itself aria-disabled).
 */
function Act({
  variant = "secondary",
  icon,
  children,
  ...rest
}: {
  variant?: "secondary" | "ghost";
  icon: ReactNode;
  children: ReactNode;
  disabled: boolean;
  onClick: () => void;
}) {
  return (
    <button type="button" className={`tm-btn tm-btn-${variant} tm-btn-sm`} {...rest}>
      {icon}
      <span className="tm-btn-text">{children}</span>
    </button>
  );
}
