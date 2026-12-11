// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useId, useRef, useState, useSyncExternalStore } from "react";

import { Folder, GitBranch, TerminalMark } from "@/design/icons.tsx";

import type { TerminalController } from "./controller.ts";
import {
  browse,
  continues,
  highlightShell,
  inputRows,
  lineCount,
  normalizePaste,
  onFirstLine,
  onLastLine,
} from "./term-input.ts";
import "./composer.css";

/**
 * The command input under a shell pane, as the reference has it: chips for
 * the shell, folder and branch, then a multi-line field with shell colours.
 * Enter runs; Shift+Enter, Alt+Enter or a trailing backslash adds a line; a
 * multi-line paste keeps its lines and never runs by itself; Up and Down
 * browse history from the first and last line.
 *
 * It shows only while the shell waits at a prompt it marks (OSC 133) on the
 * normal screen: while a command runs, a full-screen program has the screen
 * or the shell asks for a password, it steps aside and keys go straight to
 * the terminal. A shell without marks keeps the plain terminal.
 */
export function Composer({
  controller,
  branch,
}: {
  controller: TerminalController;
  /** The Git branch of the pane's project, for its chip. */
  branch?: string | undefined;
}) {
  const state = useSyncExternalStore(controller.subscribe, controller.getComposer);
  const field = useRef<HTMLTextAreaElement>(null);
  const colours = useRef<HTMLPreElement>(null);
  const [value, setValue] = useState(() => controller.composerDraft);
  const [browsing, setBrowsing] = useState<{ at: number; draft: string } | undefined>();
  /** The input had focus when its command started, so it takes it back after. */
  const returnFocus = useRef(false);
  const hintId = useId();

  useEffect(() => {
    controller.setComposerFocus(() => field.current?.focus());
    return () => controller.setComposerFocus(undefined);
  }, [controller]);

  useEffect(() => {
    controller.setComposerDraft(value);
  }, [controller, value]);

  useEffect(() => {
    const el = field.current;
    if (!el) return;
    // Focus moves only inside this pane: never away from another pane or a dialog.
    const here = () => {
      const focused = document.activeElement;
      return (
        !focused ||
        focused === document.body ||
        focused === el ||
        Boolean(controller.terminal.element?.contains(focused))
      );
    };
    if (state.active) {
      // Back after a command the input ran; or at a fresh shell's first prompt,
      // from this pane's terminal, unless the user chose to type there.
      const inTerminal = Boolean(controller.terminal.element?.contains(document.activeElement));
      if ((returnFocus.current && here()) || (controller.composerChosen && inTerminal)) el.focus();
      returnFocus.current = false;
    } else if (returnFocus.current || document.activeElement === el) {
      // The command runs: its keys (Ctrl+C, a pager's q) go to the terminal.
      returnFocus.current = here();
      if (returnFocus.current) controller.focusTerminal();
    }
  }, [controller, state.active]);

  const submit = () => {
    if (!controller.submitComposer(value)) return;
    // An empty Enter leaves the shell at its prompt, and the input keeps focus.
    returnFocus.current = Boolean(value.trim());
    setValue("");
    setBrowsing(undefined);
  };

  const historyStep = (step: -1 | 1): boolean => {
    const history = controller.composerHistory;
    if (history.length === 0) return false;
    const draft = browsing?.draft ?? value;
    const found = browse(history, draft, browsing?.at ?? history.length, step);
    if (!found) return false;
    setBrowsing(found.at === history.length ? undefined : { at: found.at, draft });
    setValue(found.command);
    return true;
  };

  const multi = value.includes("\n");
  if (!state.integrated) return null;
  return (
    <div className="tm-composer" data-active={state.active} data-testid="composer">
      <div className="tm-composer-panel" inert={!state.active}>
        <div className="tm-composer-chips" aria-label="Session context">
          {state.shell && (
            <span className="tm-composer-chip">
              <TerminalMark aria-hidden />
              {state.shell}
            </span>
          )}
          {state.folder && (
            <span className="tm-composer-chip" title={state.folder}>
              <Folder aria-hidden />
              <span className="truncate">{state.folder}</span>
            </span>
          )}
          {branch && (
            <span className="tm-composer-chip">
              <GitBranch aria-hidden />
              {branch}
            </span>
          )}
        </div>
        <div className="tm-composer-wrap">
          <pre ref={colours} className="tm-composer-colours" aria-hidden>
            {highlightShell(value).map((token, index) => (
              // Tokens of one text in order: the index is their identity.
              // oxlint-disable-next-line react/no-array-index-key
              <span key={index} className={token.kind ? `sh-${token.kind}` : undefined}>
                {token.text}
              </span>
            ))}
            {"\n"}
          </pre>
          <textarea
            ref={field}
            aria-label={`Command for ${controller.title || controller.defaultTitle}`}
            aria-describedby={multi ? hintId : undefined}
            value={value}
            rows={inputRows(value)}
            wrap="off"
            spellCheck={false}
            autoComplete="off"
            autoCapitalize="off"
            placeholder="Run a command"
            onScroll={(event) => {
              if (!colours.current) return;
              colours.current.scrollTop = event.currentTarget.scrollTop;
              colours.current.scrollLeft = event.currentTarget.scrollLeft;
            }}
            onFocus={() => controller.chooseComposer(true)}
            onChange={(event) => {
              setValue(event.target.value);
              setBrowsing(undefined);
            }}
            onPaste={(event) => {
              const text = event.clipboardData.getData("text/plain");
              if (!text) return;
              event.preventDefault();
              const el = event.currentTarget;
              const start = el.selectionStart;
              const pasted = normalizePaste(text);
              setValue(value.slice(0, start) + pasted + value.slice(el.selectionEnd));
              setBrowsing(undefined);
              requestAnimationFrame(() =>
                el.setSelectionRange(start + pasted.length, start + pasted.length),
              );
            }}
            onKeyDown={(event) => {
              const el = event.currentTarget;
              if (event.nativeEvent.isComposing) return;
              if (event.key === "Enter") {
                if (event.shiftKey || event.altKey || continues(value, el.selectionStart)) return;
                event.preventDefault();
                submit();
                return;
              }
              const plain = !event.shiftKey && !event.altKey && !event.metaKey;
              if (event.ctrlKey && plain && (event.key === "c" || event.key === "C")) {
                // Copy a selection; clear a line; on an empty line, interrupt as a shell does.
                if (el.selectionStart !== el.selectionEnd) return;
                event.preventDefault();
                if (value) {
                  setValue("");
                  setBrowsing(undefined);
                } else controller.interrupt();
                return;
              }
              if (event.ctrlKey && plain && event.key === "l") {
                event.preventDefault();
                controller.type("\u000c");
                return;
              }
              if (
                (event.key === "ArrowUp" &&
                  !event.ctrlKey &&
                  onFirstLine(value, el.selectionStart)) ||
                (event.key === "ArrowDown" && !event.ctrlKey && onLastLine(value, el.selectionEnd))
              ) {
                if (historyStep(event.key === "ArrowUp" ? -1 : 1)) event.preventDefault();
                return;
              }
              if (event.key === "Escape") {
                if (browsing) {
                  event.preventDefault();
                  setValue(browsing.draft);
                  setBrowsing(undefined);
                } else if (!value) {
                  // Keys go to the shell itself, for its own completion or editing,
                  // until the user comes back to the input.
                  event.preventDefault();
                  controller.chooseComposer(false);
                  controller.focusTerminal();
                }
              }
            }}
          />
        </div>
        {multi && (
          <div id={hintId} className="tm-composer-hint">
            Enter runs all {lineCount(value)} lines. Shift+Enter adds a line.
          </div>
        )}
      </div>
    </div>
  );
}
