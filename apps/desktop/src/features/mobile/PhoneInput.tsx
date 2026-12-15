// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type CompositionEvent,
  type FocusEvent,
  type FormEvent,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import type { Workbench } from "@/app/workbench.ts";
import { ArrowUp, Maximize } from "@/design/icons.tsx";
import type { ListedAgent } from "@/features/agents/agents-list.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { visibleText } from "@/features/terminal/visible-text.ts";
import type { Tab } from "@/features/workspace/workspace.ts";
import { PhoneDictation } from "./PhoneDictation.tsx";

const noSubscribe = () => () => {};

function revealFocusedKey(event: FocusEvent<HTMLDivElement>) {
  event.target.scrollIntoView({ block: "nearest", inline: "nearest" });
}

type Latch = "off" | "once" | "locked";
type DraftField = HTMLInputElement | HTMLTextAreaElement;
type DraftPosition = { start: number | null; end: number | null };
type DraftEdit = {
  value: string;
  position: DraftPosition | null;
  composition: string | undefined;
  dictated: boolean;
  selectedReplacement: boolean;
};
type DraftHistory = {
  undo: DraftEdit[];
  redo: DraftEdit[];
  exhausted: boolean;
};

// The browser owns undo. Keep at most 64 Ki UTF-16 units of evidence about
// submission mode; when that evidence is lost, a restored draft needs a paste.
const maxDraftEdits = 32;
const maxEditUnits = 2048;

function rememberDraft(history: DraftHistory, stack: DraftEdit[], edit: DraftEdit) {
  if (history.exhausted) return;
  if (
    history.undo.length + history.redo.length >= maxDraftEdits ||
    edit.value.length + (edit.composition?.length ?? 0) > maxEditUnits
  ) {
    history.undo.length = 0;
    history.redo.length = 0;
    history.exhausted = true;
    return;
  }
  stack.push(edit);
}

function position(field: DraftField): DraftPosition {
  return { start: field.selectionStart, end: field.selectionEnd };
}

const arrows = [
  ["Up", "↑", "A"],
  ["Down", "↓", "B"],
  ["Left", "←", "D"],
  ["Right", "→", "C"],
] as const;

function controlByte(key: string): string | undefined {
  if (key === " " || key === "@") return "\u0000";
  if (key === "?") return "\u007f";
  if (key.length !== 1 || key.charCodeAt(0) > 127) return undefined;
  const code = key.toUpperCase().charCodeAt(0);
  return code >= 65 && code <= 95 ? String.fromCharCode(code - 64) : undefined;
}

function questionFor(rows: readonly ListedAgent[] | undefined, session: number | undefined) {
  if (session === undefined) return undefined;
  return rows?.find(
    (row) =>
      row.attached &&
      !row.stale &&
      !row.cancelling &&
      row.activity === "needsInput" &&
      row.inputKind === "question" &&
      (row.source === "osc7501" || row.source === "hook") &&
      row.answers?.session === String(session) &&
      row.answers.keys.length > 0,
  );
}

export function PhoneInput({
  shell,
  terminal,
  tab,
  project,
  uploadProject,
  host,
  branch,
  composing,
  secret,
  compose,
}: {
  shell: Workbench;
  terminal: TerminalController;
  tab: Tab;
  project: string;
  uploadProject: string | undefined;
  host: string;
  branch: string | null | undefined;
  composing: boolean;
  secret: boolean;
  compose: (open: boolean) => void;
}) {
  const [ctrl, setCtrl] = useState<Latch>("off");
  const [text, setText] = useState("");
  const [listening, setListening] = useState(false);
  const [dictated, setDictated] = useState(false);
  const replacement = useRef<DraftHistory | null>(null);
  const beforeEdit = useRef<DraftPosition | null>(null);
  const beforeComposition = useRef<{ value: string; position: DraftPosition } | null>(null);
  const [hasPassword, setHasPassword] = useState(false);
  const field = useRef<HTMLInputElement>(null);
  const editor = useRef<HTMLTextAreaElement>(null);
  useLayoutEffect(() => {
    const rememberSelection = (event: Event) => {
      const input = editor.current ?? field.current;
      if (input && input === event.target) beforeEdit.current = position(input);
    };
    if (!secret) document.addEventListener("beforeinput", rememberSelection, true);
    return () => document.removeEventListener("beforeinput", rememberSelection, true);
  }, [secret]);
  const expandedBefore = useRef(false);
  useLayoutEffect(() => {
    if (composing) editor.current?.focus();
    else if (expandedBefore.current) field.current?.focus();
    expandedBefore.current = composing;
  }, [composing]);
  const session = useSyncExternalStore(terminal.subscribe, () => terminal.sessionId);
  const store = shell.agentSessions;
  const agents = useSyncExternalStore(store?.subscribe ?? noSubscribe, () => store?.getSnapshot());
  const row = questionFor(agents?.error ? undefined : agents?.rows, session);
  const answers = row?.answers;
  const answerStatus = useSyncExternalStore(terminal.subscribe, () =>
    row && answers ? terminal.questionAnswerStatus(row.key, answers.revision) : undefined,
  );
  const status = useSyncExternalStore(terminal.subscribe, terminal.getStatus);
  const fresh = useSyncExternalStore(terminal.subscribe, () => !terminal.awaitingFreshScreen);
  const locked = useSyncExternalStore(terminal.subscribe, () => terminal.inputLocked);
  const disabled = locked || !fresh || status.kind !== "running" || session === undefined;
  const live = () =>
    !disabled &&
    shell.workspace.activeTab?.focused === tab.focused &&
    shell.workspace.terminal(tab.focused) === terminal &&
    terminal.sessionId === session &&
    terminal.getStatus().kind === "running" &&
    !terminal.awaitingFreshScreen &&
    !terminal.inputLocked;
  const send = (data: string, paste = false) => {
    if (live()) terminal.inputToPane(data, paste);
  };
  const release = () => {
    if (ctrl === "once") setCtrl("off");
  };
  const clearDraft = () => {
    setText("");
    setDictated(false);
    replacement.current = null;
    beforeComposition.current = null;
  };
  const key = (data: string) => {
    if (!live()) return;
    if (!secret && (data === "\u001b" || data === "\u0003")) clearDraft();
    send(data);
    release();
    field.current?.focus();
  };
  const applyCtrl = (value: string) => {
    const byte = ctrl !== "off" ? controlByte(value) : undefined;
    if (byte === undefined) return false;
    key(byte);
    return true;
  };
  const changeDraft = (
    previous: string,
    selection: DraftPosition | null,
    replaces: boolean,
    composition?: string,
  ) => {
    let history = replacement.current;
    if (dictated && !history) {
      history = { undo: [], redo: [], exhausted: false };
      replacement.current = history;
    }
    if (history && !history.exhausted) {
      history.redo.length = 0;
      rememberDraft(history, history.undo, {
        value: previous,
        position: selection,
        composition,
        dictated,
        selectedReplacement:
          replaces &&
          previous.length > 0 &&
          selection?.start === 0 &&
          selection.end === previous.length,
      });
    }
    if (replaces) setDictated(false);
  };
  const trackDraftInput = (event: FormEvent<DraftField>) => {
    const input = event.nativeEvent;
    const selection = beforeEdit.current;
    beforeEdit.current = null;
    if (secret || !(input instanceof InputEvent) || input.isComposing) return;
    const value = event.currentTarget.value;
    const history = replacement.current;
    if (input.inputType === "historyUndo" || input.inputType === "historyRedo") {
      if (!history) return;
      if (history.exhausted) {
        setDictated(true);
        return;
      }
      const undo = input.inputType === "historyUndo";
      const source = undo ? history.undo : history.redo;
      const destination = undo ? history.redo : history.undo;
      const restored = position(event.currentTarget);
      // Undo normally restores the group's original selection. IMEs can restore
      // the preedit range instead, so also match the value their commit produced.
      const index = source.findLastIndex(
        (step) =>
          step.value === value &&
          (!undo ||
            step.composition === text ||
            !step.position ||
            (step.position.start === restored.start && step.position.end === restored.end)),
      );
      const edit = source[index];
      // Grouped deletion and typing can pass through a keyboard copy of the
      // dictated value at the same caret. Only a separate whole-field replacement
      // with its restored selection identifies the typed copy in that case.
      const ambiguous =
        undo &&
        !(edit?.selectedReplacement && restored.start === 0 && restored.end === value.length) &&
        source.some((step) => step.dictated && step.value === value);
      // Redo reverses the last observed Undo. Preserve the original selection
      // for a later Undo even if the caret moved before Redo.
      const selectedReplacement =
        !ambiguous && (undo || index === source.length - 1) && !!edit?.selectedReplacement;
      source.length = ambiguous ? 0 : Math.max(index, 0);
      rememberDraft(history, destination, {
        value: text,
        position: !undo && selectedReplacement ? { start: 0, end: text.length } : selection,
        composition: undefined,
        dictated,
        selectedReplacement,
      });
      setDictated(history.exhausted || ambiguous || (edit?.dictated ?? true));
      return;
    }
    if (!dictated && !history) return;
    if (
      input.inputType === "insertText" &&
      input.data &&
      event.currentTarget === field.current &&
      ctrl !== "off" &&
      controlByte(input.data) !== undefined
    )
      return;
    if (input.inputType === "insertFromComposition" && beforeComposition.current) return;
    // Keep the empty draft's mode until new text arrives. Undo can restore an
    // entire group of deletions without revisiting the last character deleted.
    const replaces =
      value !== "" &&
      (text === "" ||
        ((input.inputType === "insertText" || input.inputType === "insertFromComposition") &&
          input.data === value));
    changeDraft(
      text,
      selection,
      replaces,
      input.inputType === "insertFromComposition" ? value : undefined,
    );
  };
  const draftEvents = {
    onInput: trackDraftInput,
    onCompositionStart: (event: CompositionEvent<DraftField>) => {
      beforeComposition.current =
        !secret && (dictated || replacement.current)
          ? { value: text, position: position(event.currentTarget) }
          : null;
    },
    onCompositionEnd: (event: CompositionEvent<DraftField>) => {
      const previous = beforeComposition.current;
      beforeComposition.current = null;
      if (previous && event.data) {
        const value = event.currentTarget.value;
        changeDraft(previous.value, previous.position, event.data === value, value);
      }
    },
  };
  const submit = () => {
    if (!live() || listening) return;
    if (secret) {
      const password = field.current;
      if (password?.value && terminal.atSecretPrompt) {
        send(password.value);
        send("\r");
        password.value = "";
        setHasPassword(false);
      }
      return;
    }
    if (!text.trim() || terminal.atSecretPrompt) return;
    if (composing || dictated) {
      const input = editor.current ?? field.current;
      if (!input) return;
      const displayed = input.value;
      input.focus();
      terminal.inputToPane(text, true, () => {
        if (input !== (editor.current ?? field.current) || input.value !== displayed) return;
        clearDraft();
        compose(false);
      });
      return;
    }
    send(text);
    send("\r");
    clearDraft();
  };
  const spec = terminal.spec;
  const agent = spec.kind === "plain-agent" || tab.kind === "agent";
  const hostName =
    spec.kind === "serial" ? spec.port.path : spec.kind === "plain-agent" ? spec.hostLabel : host;
  const context = project + " on " + hostName + (branch ? ", " + branch : "");
  const uploadTarget =
    composing && !disabled && !secret && shell.files?.uploadForAgent && uploadProject
      ? shell.diffNotes
          .targets(uploadProject, agents)
          .find((target) => target.paneId === tab.focused && target.sessionId === session)
      : undefined;

  if (composing)
    return (
      <form
        className="tm-phone-compose"
        onSubmit={(event) => {
          event.preventDefault();
          submit();
        }}
      >
        <label htmlFor="phone-compose-text">{context}</label>
        <textarea
          id="phone-compose-text"
          ref={editor}
          placeholder={agent ? "Message the agent" : "Type a command"}
          value={text}
          {...draftEvents}
          onChange={(e) => setText(e.target.value)}
        />
        {!disabled && !secret && (
          <PhoneDictation
            listening={listening}
            setListening={setListening}
            append={(words) => {
              if (!live() || terminal.atSecretPrompt) return;
              replacement.current = null;
              setText((draft) => draft + (draft && !/\s$/u.test(draft) ? " " : "") + words);
              setDictated(true);
            }}
          />
        )}
        {uploadProject && uploadTarget && (
          <button
            type="button"
            className="tm-btn"
            disabled={listening}
            onClick={() => {
              if (live() && !terminal.atSecretPrompt)
                shell.agentContext.showAgentUpload(uploadProject, uploadTarget);
            }}
          >
            Upload file or image
          </button>
        )}
        <button
          type="submit"
          className="tm-btn tm-btn-primary"
          disabled={disabled || listening || !text.trim()}
        >
          Send to terminal <ArrowUp size={18} />
        </button>
      </form>
    );
  if (!secret && row && answers && answerStatus !== "accepted") {
    const current = () => {
      const snapshot = store?.getSnapshot();
      const now = questionFor(snapshot?.error ? undefined : snapshot?.rows, terminal.sessionId);
      return live() && now?.answers?.revision === answers.revision;
    };
    return (
      <div className="tm-phone-keys smart" role="toolbar" aria-label="Agent answers">
        {row.question && (
          <p className="tm-phone-question" dir="auto">
            {visibleText(row.question)}
          </p>
        )}
        <div className="tm-phone-key-scroll" onFocus={revealFocusedKey}>
          {answers.keys.map(([hotkey, label]) => {
            const shownLabel = visibleText(label);
            return (
              <button
                type="button"
                key={hotkey}
                disabled={disabled || answerStatus === "pending"}
                aria-label={`${hotkey} ${shownLabel}, answer`}
                onClick={() => {
                  if (!current() || terminal.questionAnswerStatus(row.key, answers.revision))
                    return;
                  void terminal.answerQuestion(row.key, answers.revision, hotkey).then((sent) => {
                    if (!sent) {
                      shell.toast("The question changed or its terminal is unavailable");
                    }
                  });
                }}
              >
                <b>{hotkey}</b> <span>{shownLabel}</span>
              </button>
            );
          })}
        </div>
        <button
          type="button"
          disabled={disabled}
          onClick={() => {
            if (current()) void store?.cancel(row.key, (reason) => shell.toast(reason));
          }}
        >
          Stop
        </button>
      </div>
    );
  }
  return (
    <div className="tm-phone-input">
      <div className="tm-phone-keys" role="toolbar" aria-label="Terminal keys">
        <div className="tm-phone-key-scroll" onFocus={revealFocusedKey}>
          <button type="button" disabled={disabled} onClick={() => key("\u001b")}>
            Esc
          </button>
          <button
            type="button"
            disabled={disabled}
            aria-label={
              ctrl === "off"
                ? "Ctrl"
                : ctrl === "once"
                  ? "Ctrl, held for the next key"
                  : "Ctrl, locked"
            }
            aria-pressed={ctrl === "off" ? false : ctrl === "once" ? "mixed" : true}
            onKeyDown={(event) => {
              if (
                !event.nativeEvent.isComposing &&
                event.key !== " " &&
                ctrl !== "off" &&
                applyCtrl(event.key)
              ) {
                event.preventDefault();
              }
            }}
            onClick={(event) => {
              setCtrl(ctrl === "off" ? "once" : ctrl === "once" ? "locked" : "off");
              if (event.detail > 0) field.current?.focus();
            }}
          >
            Ctrl
          </button>
          <button type="button" disabled={disabled} onClick={() => key("\t")}>
            Tab
          </button>
          {arrows.map(([name, symbol, final]) => (
            <button
              type="button"
              key={name}
              disabled={disabled}
              aria-label={name}
              onClick={() =>
                key(
                  (ctrl !== "off"
                    ? "\u001b[1;5"
                    : terminal.terminal.modes.applicationCursorKeysMode
                      ? "\u001bO"
                      : "\u001b[") + final,
                )
              }
            >
              {symbol}
            </button>
          ))}
        </div>
        <button
          className="expand"
          type="button"
          aria-label="Expand input"
          disabled={disabled || secret}
          onClick={() => compose(true)}
        >
          <Maximize size={18} />
        </button>
      </div>
      <form
        className="tm-phone-command"
        onSubmit={(event) => {
          event.preventDefault();
          submit();
        }}
      >
        <input
          ref={field}
          aria-label={secret ? "Password" : "Command"}
          type={secret ? "password" : "text"}
          disabled={disabled}
          placeholder={agent ? "Message the agent" : "Type a command"}
          value={secret ? undefined : text}
          {...draftEvents}
          autoComplete="off"
          autoCapitalize="off"
          spellCheck={false}
          onKeyDown={(event) => {
            if (
              !event.nativeEvent.isComposing &&
              event.keyCode !== 229 &&
              ctrl !== "off" &&
              applyCtrl(event.key)
            )
              event.preventDefault();
          }}
          onChange={(event) => {
            if (secret) {
              setHasPassword(event.target.value.length > 0);
              return;
            }
            const input = event.nativeEvent;
            const inserted =
              input instanceof InputEvent && !input.isComposing && input.inputType === "insertText"
                ? input.data
                : null;
            if (typeof inserted !== "string" || !applyCtrl(inserted)) setText(event.target.value);
          }}
        />
        <button
          type="submit"
          aria-label="Send"
          disabled={disabled || (secret ? !hasPassword : !text.trim())}
        >
          <ArrowUp size={18} />
        </button>
      </form>
    </div>
  );
}
