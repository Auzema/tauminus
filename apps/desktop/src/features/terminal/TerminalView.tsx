// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useEffectEvent, useId, useRef, useState, useSyncExternalStore } from "react";

import { PRESS_FOCUS_ATTR } from "@/design/focus.ts";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { CodexApprovalNote } from "@/features/agents/CodexApprovalNote.tsx";
import { PromptDialog } from "@/features/ssh/PromptDialog.tsx";

import { terminalWheelZoom } from "./wheel-zoom.ts";
import { PaneFailure } from "./PaneFailure.tsx";
import {
  connectionDetail,
  connectionOf,
  observedAt,
  runtimeIssue,
} from "@/features/hosts/host-status.ts";
import { sizeText } from "@/features/files/transfer-text.ts";
import type {
  CompletionState,
  LiveSessionStep,
  TerminalController,
  TerminalStatus,
} from "./controller.ts";
import { BlockLayer } from "./BlockLayer.tsx";
import { FindBar } from "./FindBar.tsx";
import { HerdrWaiting } from "./HerdrWaiting.tsx";
import { PasteConfirmDialog } from "./PasteConfirmDialog.tsx";
import { type ZmodemState, SETTLE } from "./zmodem.ts";

interface TerminalViewProps {
  controller: TerminalController;
  localWindows?: boolean;
  className?: string;
  onUnlockVault?: (retry: () => void) => void;
  /** Shows the review of the pane's saved host, then retries. */
  onReview?: (retry: () => void, host: string | undefined) => void;
  /** Opens where the host's runtime is updated, for a core too old to use. */
  onFixRuntime?: (host: string | undefined) => void;
  /** The folder of the pane's own project, for the paste question. */
  project?: string | undefined;
  /** The tab's shown name, for paste target confirmation. */
  tab?: string | undefined;
  /** Ctrl+wheel (Cmd+wheel on macOS) over the terminal: one font step up or down. */
  onZoom?: ((direction: -1 | 1) => void) | undefined;
}

/**
 * The host's padding above and beside the cells; the completion layer copies it.
 * None at the right: xterm keeps its scrollbar's width there (14 px) beside
 * the last column, so the text sits as far from the right edge as from the left.
 */
const HOST_PAD = "pl-3 pr-0 pt-2";

/** Shows a terminal. Mounting attaches it; unmounting detaches it and keeps the session. */
export function TerminalView({
  controller,
  localWindows,
  className,
  onUnlockVault,
  onReview,
  onFixRuntime,
  project,
  tab,
  onZoom,
}: TerminalViewProps) {
  const hostRef = useRef<HTMLDivElement>(null);
  const rootRef = useRef<HTMLDivElement>(null);
  const status = useSyncExternalStore(controller.subscribe, controller.getStatus);
  const [confirmResume, setConfirmResume] = useState<() => void>();
  const control = useSyncExternalStore(controller.subscribe, controller.getDesktopControl);
  const screenGap = useSyncExternalStore(controller.subscribe, controller.getScreenGap);
  const checkpointUnavailable = useSyncExternalStore(
    controller.subscribe,
    controller.getCheckpointUnavailable,
  );
  const conversation = useSyncExternalStore(
    controller.subscribeSpec,
    () => controller.lostConversation,
  );
  const adviceId = useId();
  const explainResume =
    localWindows && conversation?.cli === "codex" && conversation.hostId === null;
  const refusal =
    status.kind === "failed" &&
    status.code === "unsupported_codex_approval" &&
    controller.spec.kind === "plain-agent" &&
    controller.spec.hostId === null
      ? controller.spec
      : undefined;
  const liveSession = useSyncExternalStore(controller.subscribe, controller.getLiveSession);
  const prompt = useSyncExternalStore(controller.subscribe, controller.getPrompt);
  const pasteRequest = useSyncExternalStore(controller.subscribe, controller.getPasteRequest);
  const recording = useSyncExternalStore(controller.subscribe, controller.getRecording);
  const taskPortConflict = useSyncExternalStore(
    controller.subscribe,
    controller.getTaskPortConflict,
  );
  const fill = useSyncExternalStore(controller.subscribe, controller.getFill);
  const completion = useSyncExternalStore(controller.subscribe, controller.getCompletion);
  const receive = useSyncExternalStore(controller.subscribe, controller.getZmodem);
  const remote =
    controller.spec.kind !== "local" &&
    !(controller.spec.kind === "plain-agent" && controller.spec.hostId === null);
  const runtime = controller.spec.kind === "runtime" || controller.spec.kind === "runtime-new";

  // Ctrl+wheel zooms this terminal's font. Not passive, on this terminal
  // only, so the page never zooms and scrolling elsewhere never waits on it.
  const zoom = useEffectEvent((direction: -1 | 1) => onZoom?.(direction));
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return undefined;
    const onWheel = terminalWheelZoom((direction) => zoom(direction));
    host.addEventListener("wheel", onWheel, { capture: true, passive: false });
    return () => host.removeEventListener("wheel", onWheel, { capture: true });
  }, []);

  useEffect(() => {
    const host = hostRef.current;
    if (!host) {
      return undefined;
    }
    controller.attach(host);
    // The host's own padding, outside the terminal's cells, focuses the pane
    // too; a drag that selected text keeps its selection.
    const click = (event: MouseEvent) => {
      if (event.button !== 0 || controller.terminal.hasSelection()) return;
      if (event.target === host) controller.focus();
    };
    host.addEventListener("mouseup", click);
    return () => {
      host.removeEventListener("mouseup", click);
      controller.detach();
    };
  }, [controller]);

  return (
    <div
      ref={rootRef}
      className={`tm-terminal-view relative flex flex-col ${className ?? ""}`}
      style={{ minWidth: 0 }}
    >
      {taskPortConflict && (
        <output className="border-b border-line bg-surface-1 px-3 py-1.5 text-xs">
          {taskPortConflict}
        </output>
      )}
      {/*
        Sized by the layout alone: with size containment the terminal's own
        width cannot widen the pane, which fit would answer with more columns
        and a wider terminal, a loop that ran 30 times a second on macOS.
        FitAddon reads this host's computed width and height. Content-box keeps its
        padding outside the grid, including the last row of a full-screen TUI.
        During folder repair the failed
        terminal is inert so focusing its pane cannot steal the repair field's input.
      */}
      <div
        ref={hostRef}
        inert={refusal !== undefined || (status.kind === "failed" && status.projectFolder === true)}
        className={`terminal-host box-content min-h-0 flex-1 ${HOST_PAD} pb-1`}
        style={{ minWidth: 0, contain: "strict" }}
        data-testid="terminal-host"
        {...{ [PRESS_FOCUS_ATTR]: "" }}
      />
      {screenGap && (status.kind === "running" || status.kind === "cached") && (
        <p role="alert" className="border-t border-line px-3 py-1 text-sm text-warn">
          {checkpointUnavailable ? (
            <>
              The host could not restore this screen. The session is still running.{" "}
              <button
                type="button"
                className="tm-btn tm-btn-sm"
                onClick={() => controller.resumeLiveOutput()}
              >
                Resume with a blank screen
              </button>
            </>
          ) : (
            "Screen out of sync. Input is locked until a fresh screen is attached."
          )}
        </p>
      )}
      {!screenGap && status.kind === "running" && control?.local === false && (
        <div
          data-block-obstacle
          className="absolute right-2 bottom-2 flex items-center gap-2 rounded-md border border-line bg-surface-1 px-3 py-1 text-sm shadow"
        >
          <output className="min-w-0 flex-1">
            {control.error ?? "Watching. Another device controls this terminal."}
          </output>
          <button
            type="button"
            className="tm-btn tm-btn-sm"
            disabled={control.pending}
            onClick={() => void controller.takeControl()}
          >
            Take control
          </button>
        </div>
      )}
      <BlockLayer controller={controller} area={rootRef} />
      <FindBar controller={controller} />
      {explainResume && controller.resumeConversation && (
        <div id={adviceId} className="min-h-0 overflow-auto px-3 py-1 text-xs">
          <CodexApprovalNote conversation={conversation} />
        </div>
      )}
      {conversation && controller.resumeConversation && (
        <button
          type="button"
          className="tm-btn tm-btn-primary mx-2 my-1 self-start"
          aria-describedby={explainResume ? adviceId : undefined}
          onClick={() => {
            const confirm = controller.resumeConversation?.();
            if (confirm) setConfirmResume(() => confirm);
          }}
        >
          Resume conversation
        </button>
      )}
      {confirmResume && (
        <Dialog
          title="Discard unsent chat draft?"
          size="sm"
          destructive
          onClose={() => setConfirmResume(undefined)}
          footer={
            <>
              <Button onClick={() => setConfirmResume(undefined)}>Cancel</Button>
              <Button
                variant="primary"
                onClick={() => {
                  setConfirmResume(undefined);
                  confirmResume();
                }}
              >
                Discard and resume
              </Button>
            </>
          }
        >
          Resuming replaces this pane and discards its unsent chat draft, even if the agent fails to
          start.
        </Dialog>
      )}
      {status.kind === "starting" && remote && !prompt && (
        <output
          data-connecting
          className="absolute top-2 right-3 flex items-center gap-2 rounded-full border border-line bg-surface-3 px-3 py-1 text-xs text-muted shadow-lg"
        >
          <span aria-hidden className="size-1.5 rounded-full bg-accent" />
          Connecting to {controller.defaultTitle}…
          {controller.inputLocked && " Type after the session opens."}
        </output>
      )}
      {status.kind === "cached" && (
        <CachedPane status={status} liveSession={liveSession} controller={controller} />
      )}
      {status.kind === "exited" && (
        <output className="block border-t border-line bg-surface-1 px-3 py-1.5 text-xs text-muted">
          {remote ? "Connection closed" : "Process exited"}
          {status.code === null ? "" : ` with code ${status.code}`}
        </output>
      )}
      {refusal && (
        <div role="alert" className="absolute inset-0 overflow-auto bg-terminal p-4 text-sm">
          <strong>Codex did not start</strong>
          <CodexApprovalNote refused conversation={refusal.conversation} />
          <p className="mt-2">
            {refusal.conversation
              ? "Keep this pane in your workspace. On restore, check the project folder and run mode before choosing Resume conversation."
              : refusal.taskCheckout
                ? "Reopen Task worktrees, check the branch and folder, then use Choose agent to select Codex."
                : "Check the project and working folder, then choose Codex again."}
          </p>
        </div>
      )}
      {status.kind === "failed" &&
        !refusal &&
        (status.waiting === true ? (
          <HerdrWaiting
            host={controller.defaultTitle}
            onRescan={() => controller.rescanHerdr()}
            onStartCore={controller.startHerdr}
          />
        ) : status.projectFolder ? (
          <div
            role="alert"
            className="flex flex-wrap items-center gap-2 border-t border-line p-2 text-sm"
          >
            <span>{status.message}</span>
            {controller.changeSavedFolder && (
              <form
                className="flex items-center gap-2"
                onSubmit={(event) => {
                  event.preventDefault();
                  const input = event.currentTarget.elements.namedItem("folder");
                  if (!(input instanceof HTMLInputElement) || !input.value) return;
                  const error = controller.changeSavedFolder?.(input.value);
                  if (error) {
                    input.setCustomValidity(error);
                    input.reportValidity();
                  }
                }}
              >
                <label>
                  New folder{" "}
                  <input
                    name="folder"
                    required
                    defaultValue={controller.repairFolder}
                    onInput={(event) => event.currentTarget.setCustomValidity("")}
                  />
                </label>
                <button type="submit" className="tm-btn">
                  Open in this folder
                </button>
              </form>
            )}
            {controller.chooseFolder && (
              <button type="button" className="tm-btn" onClick={controller.chooseFolder}>
                Choose another folder
              </button>
            )}
            <button type="button" className="tm-btn" onClick={() => controller.retry()}>
              Retry
            </button>
          </div>
        ) : status.agentLost === true ? (
          <div
            role="alert"
            className="flex flex-wrap items-center gap-2 border-t border-line bg-surface-1 px-3 py-1 text-xs"
          >
            <span className="min-w-0 flex-1">{status.message}</span>
            <button
              type="button"
              className="tm-btn tm-btn-ghost tm-btn-sm"
              onClick={() => controller.startNewAgent()}
            >
              Start new agent
            </button>
          </div>
        ) : !controller.openFresh &&
          controller.spec.kind === "unavailable" &&
          controller.spec.saved.kind === "unavailable" &&
          (controller.spec.saved.reason === "plainAgent" ||
            controller.spec.saved.reason === "plainAgentExited" ||
            controller.spec.saved.reason === "notRestorable") ? (
          <output className="border-t border-line px-3 py-1 text-sm text-muted">
            {status.message}
          </output>
        ) : controller.spec.kind === "unavailable" && controller.openFresh ? (
          <div className="flex items-center gap-2 border-t border-line bg-surface-1 px-3 py-1 text-xs">
            <output className="min-w-0 flex-1">{status.message}</output>
            <button
              type="button"
              className="tm-btn tm-btn-ghost tm-btn-sm"
              onClick={controller.openFresh}
            >
              New terminal
            </button>
          </div>
        ) : remote ? (
          <PaneFailure
            target={controller.defaultTitle}
            code={status.code}
            errorClass={status.errorClass}
            message={status.message}
            docked={runtime || status.afterLoss === true}
            sessionOnHost={controller.spec.kind === "runtime"}
            {...(runtime && controller.newSession ? { onNewSession: controller.newSession } : {})}
            {...(controller.spec.kind === "runtime" &&
            controller.spec.key.instance.startsWith("herdr:")
              ? { herdr: true }
              : {})}
            onRetry={() => controller.retry()}
            {...(controller.rescan ? { onRescan: controller.rescan } : {})}
            {...(onUnlockVault ? { onUnlockVault } : {})}
            {...(onFixRuntime
              ? {
                  onFixRuntime: () =>
                    onFixRuntime(
                      "hostId" in controller.spec
                        ? (controller.spec.hostId ?? undefined)
                        : undefined,
                    ),
                }
              : {})}
            {...(onReview
              ? {
                  onReview: (retry: () => void) =>
                    onReview(
                      retry,
                      "hostId" in controller.spec
                        ? (controller.spec.hostId ?? undefined)
                        : undefined,
                    ),
                }
              : {})}
          />
        ) : (
          <output className="block border-t border-line bg-surface-1 px-3 py-1.5 text-xs text-error">
            Could not start the shell: {status.message}
            {(controller.restoredLocal ||
              (controller.spec.kind === "local" && status.code === "unavailable")) && (
              <button type="button" className="tm-btn ml-2" onClick={() => controller.retry()}>
                Retry
              </button>
            )}
          </output>
        ))}
      {(fill?.kind === "echoed" || fill?.kind === "failed") && (
        <p
          role="alert"
          data-block-obstacle
          data-testid={fill.kind === "echoed" ? "password-echoed" : "password-failed"}
          className="absolute right-3 bottom-2 max-w-[70%] rounded-md bg-warn px-2 py-1 text-xs font-medium text-black shadow"
        >
          {fill.kind === "echoed"
            ? "The host showed what was typed: it may not have asked for a password. Ctrl+U clears the line before Enter."
            : `No password typed: ${fill.message}`}
        </p>
      )}
      {completion && <CompletionList controller={controller} completion={completion} />}
      {fill?.kind === "offer" && (
        <button
          type="button"
          tabIndex={-1}
          data-testid="password-fill"
          data-block-obstacle
          title={`Types the vault password for ${fill.login}, without Enter`}
          className="tm-btn tm-btn-sm absolute right-3 bottom-2 bg-background text-xs shadow"
          onClick={() => {
            void controller.fillPassword().then((outcome) => {
              if (outcome === "locked") {
                onUnlockVault?.(() => void controller.fillPassword());
              }
            });
            controller.focus();
          }}
        >
          {fill.identity === null
            ? `Type the vault password for ${fill.login}`
            : `Type the password of ${fill.identity} (${fill.login})`}
        </button>
      )}
      {recording && (
        <output
          data-testid="recording-status"
          data-recording
          data-block-obstacle
          // Below the Broadcast badge when the pane has one, so both show; above a
          // command's header.
          className="inline-flex items-center rounded-full px-1.5 text-xs bg-prod-fill font-bold text-on-primary absolute top-2 right-3 z-[4] in-data-[broadcast=true]:top-9"
          title="This pane is being recorded"
        >
          ● REC
        </output>
      )}
      {receive && <Receive controller={controller} state={receive} />}
      {prompt && <PromptDialog prompt={prompt} onAnswer={(answer) => controller.answer(answer)} />}
      {pasteRequest && (
        <PasteConfirmDialog
          request={pasteRequest}
          host={controller.spec.kind === "local" ? "This computer" : controller.defaultTitle}
          project={project}
          tab={tab}
          onAnswer={(paste) => controller.answerPaste(paste)}
        />
      )}
    </div>
  );
}

/**
 * Files the host sends with `sz`: asked first, then their progress, then
 * where they went. Nothing goes back to the host before Receive.
 */
function Receive({ controller, state }: { controller: TerminalController; state: ZmodemState }) {
  // An offer's buttons wait a moment: a click meant for what was there
  // before must not answer it.
  const shownAt = state.kind === "offered" ? state.shownAt : 0;
  const [settledFor, setSettledFor] = useState(0);
  useEffect(() => {
    if (shownAt === 0) return undefined;
    const timer = setTimeout(() => setSettledFor(shownAt), shownAt + SETTLE - performance.now());
    return () => clearTimeout(timer);
  }, [shownAt]);
  const settled = settledFor === shownAt;
  return (
    <output
      data-testid="receive"
      className="flex items-center gap-2 border-t border-line bg-surface-1 px-3 py-1 text-xs"
    >
      {state.kind === "offered" && (
        <>
          <span className="min-w-0 flex-1">
            {state.wants === "receive"
              ? `${controller.defaultTitle} wants to send files (${state.protocol === "trzsz" ? "tsz" : "Zmodem"}). They go to Downloads/Tauminus; Ctrl+C declines.`
              : `${controller.defaultTitle} waits for files (${state.protocol === "trzsz" ? "trz" : "rz"}). Ctrl+C declines.`}
          </span>
          <button
            type="button"
            className="tm-btn tm-btn-primary tm-btn-sm"
            disabled={state.answered || !settled}
            onClick={() => controller.answerZmodem(true)}
          >
            {state.wants === "receive" ? "Receive" : "Choose files…"}
          </button>
          <button
            type="button"
            className="tm-btn tm-btn-ghost tm-btn-sm"
            disabled={state.answered || !settled}
            onClick={() => controller.answerZmodem(false)}
          >
            Decline
          </button>
        </>
      )}
      {state.kind === "moving" && (
        <>
          <span className="min-w-0 flex-1 truncate">
            {state.folder === null ? "Sending" : "Receiving"} {state.name ?? "files"}
            {state.size === null
              ? ` · ${sizeText(state.bytes)}`
              : ` · ${sizeText(state.bytes)} of ${sizeText(state.size)}`}
            <span className="text-faint"> · Ctrl+C stops</span>
          </span>
          {state.size !== null && state.size > 0 && (
            <progress
              className="h-1 w-24"
              max={state.size}
              value={Math.min(state.bytes, state.size)}
              aria-label="Received"
            />
          )}
          <button
            type="button"
            className="tm-btn tm-btn-ghost tm-btn-sm"
            onClick={() => controller.cancelZmodem()}
          >
            Stop
          </button>
        </>
      )}
      {state.kind === "finished" && (
        <>
          <span className="min-w-0 flex-1 truncate">
            {state.files.length === 0
              ? `No file was ${state.folder === null ? "sent" : "received"}`
              : `${state.folder === null ? "Sent" : "Received"} ${names(state.files, state.moreFiles)}`}
            {state.skipped.length > 0 && (
              <span className="text-error">
                {" "}
                {state.folder === null
                  ? " · the host skipped: "
                  : " · skipped, names that cannot be saved: "}
                {names(state.skipped, state.moreSkipped)}
              </span>
            )}
          </span>
          {state.folder !== null && (
            <button
              type="button"
              className="tm-btn tm-btn-ghost tm-btn-sm"
              onClick={() => controller.revealReceived()}
            >
              Show folder
            </button>
          )}
          <button
            type="button"
            className="tm-btn tm-btn-ghost tm-btn-sm"
            onClick={() => controller.dismissZmodem()}
          >
            Close
          </button>
        </>
      )}
      {state.kind === "failed" && (
        <>
          <span className="min-w-0 flex-1 text-error">
            Transfer stopped: {state.reason}. Ctrl+C clears the line and brings the prompt back.
          </span>
          <button
            type="button"
            className="tm-btn tm-btn-ghost tm-btn-sm"
            onClick={() => controller.dismissZmodem()}
          >
            Close
          </button>
        </>
      )}
    </output>
  );
}

/** `a, b and 3 more`. */
function names(list: string[], more: number): string {
  return more > 0 ? `${list.join(", ")} and ${more} more` : list.join(", ");
}

/**
 * The current time for `observedAt`, read again at local midnight and when the
 * window comes back from sleep or the background. A view that stays mounted
 * overnight then dates a time from the day before, as Host tools does (#956).
 */
function useCurrentDay(): number {
  const [nowMs, setNowMs] = useState(Date.now);
  useEffect(() => {
    const untilMidnight = () => {
      const now = new Date();
      const midnight = new Date(now.getFullYear(), now.getMonth(), now.getDate() + 1);
      return midnight.getTime() - now.getTime();
    };
    let timer: ReturnType<typeof setTimeout> | undefined;
    // A timer that fires early, or late after sleep, reads the clock again
    // and waits for the next midnight from there.
    function read() {
      const now = Date.now();
      // Only a new day changes what `observedAt` shows.
      setNowMs((shown) =>
        new Date(shown).toDateString() === new Date(now).toDateString() ? shown : now,
      );
      clearTimeout(timer);
      timer = setTimeout(read, untilMidnight());
    }
    timer = setTimeout(read, untilMidnight());
    document.addEventListener("visibilitychange", read);
    window.addEventListener("focus", read);
    return () => {
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", read);
      window.removeEventListener("focus", read);
    };
  }, []);
  return nowMs;
}

/**
 * A cached screen and its supervised host state (spec 4.6-R6, 4.6-R7): the
 * time it was last known, and input locked until the host reconnects and
 * sends a fresh screen.
 */
function CachedPane({
  status,
  liveSession,
  controller,
}: {
  status: Extract<TerminalStatus, { kind: "cached" }>;
  liveSession: LiveSessionStep | undefined;
  controller: TerminalController;
}) {
  const removed = status.link?.kind === "removed";
  const connection = connectionOf(status.link);
  const notice = status.error ?? cachedConnectionText(status.link);
  const canOpen = !removed && connection?.kind !== "disabled";
  const retrying =
    connection?.kind === "connecting" ||
    connection?.kind === "reconnecting" ||
    (connection?.kind === "needsAttention" && connection.retryAtMs !== null);
  // The time this pane's own screen was last live, not the host's.
  const at = status.since;
  const nowMs = useCurrentDay();
  if (liveSession === "offered") {
    return (
      <div
        data-testid="cached-terminal"
        className="flex flex-wrap items-center gap-2 border-t border-line bg-surface-1 px-3 py-1 text-xs"
      >
        <output className="min-w-0 flex-1">
          Attached again. This session&apos;s client never says when its screen is complete and
          cannot be asked to confirm a redraw, so the cached screen stays and input is locked. Show
          the live session to discard the cached screen and its scrollback and watch the session,
          read only.
        </output>
        <button
          type="button"
          className="tm-btn tm-btn-primary tm-btn-sm"
          onClick={() => controller.showLiveSession()}
        >
          Show live session
        </button>
        {controller.openFresh && (
          <button
            type="button"
            className="tm-btn tm-btn-ghost tm-btn-sm"
            onClick={controller.openFresh}
          >
            New terminal
          </button>
        )}
      </div>
    );
  }
  if (liveSession === "unmarked") {
    return (
      <div
        data-testid="cached-terminal"
        className="flex flex-wrap items-center gap-2 border-t border-line bg-surface-1 px-3 py-1 text-xs"
      >
        <output className="min-w-0 flex-1">
          The screen above is the session&apos;s live output, read only. Its client does not say
          when its screen is complete and cannot be asked to confirm a redraw, so this pane cannot
          verify a fresh screen and input stays locked.
          {controller.openFresh && " Open a new terminal to type."}
        </output>
        {controller.openFresh && (
          <button
            type="button"
            className="tm-btn tm-btn-ghost tm-btn-sm"
            onClick={controller.openFresh}
          >
            New terminal
          </button>
        )}
      </div>
    );
  }
  if (liveSession === "checking") {
    return (
      <div
        data-testid="cached-terminal"
        className="flex flex-wrap items-center gap-2 border-t border-line bg-surface-1 px-3 py-1 text-xs"
      >
        <output className="min-w-0 flex-1">
          Attached again. tmux was asked to draw the whole screen again, and input opens here once
          it confirms the redraw is complete.
        </output>
        {controller.openFresh && (
          <button
            type="button"
            className="tm-btn tm-btn-ghost tm-btn-sm"
            onClick={controller.openFresh}
          >
            New terminal
          </button>
        )}
      </div>
    );
  }
  if (liveSession === "marking") {
    return (
      <div
        data-testid="cached-terminal"
        className="flex flex-wrap items-center gap-2 border-t border-line bg-surface-1 px-3 py-1 text-xs"
      >
        <output className="min-w-0 flex-1">
          Attached again. The cached screen is in the scrollback, and the screen above is the
          session&apos;s own, read only until the session says it is complete.
        </output>
        {controller.openFresh && (
          <button
            type="button"
            className="tm-btn tm-btn-ghost tm-btn-sm"
            onClick={controller.openFresh}
          >
            New terminal
          </button>
        )}
      </div>
    );
  }
  if (controller.canShowLive) {
    return (
      <div
        data-testid="cached-terminal"
        className="flex flex-wrap items-center gap-2 border-t border-line bg-surface-1 px-3 py-1 text-xs"
      >
        <output className="min-w-0 flex-1">
          Attached again. Input opens once the session says its screen is complete. If that does not
          come, show the live screen: the cached one moves to the scrollback.
        </output>
        <button
          type="button"
          className="tm-btn tm-btn-primary tm-btn-sm"
          onClick={() => controller.showLive()}
        >
          Show live screen
        </button>
        {controller.openFresh && (
          <button
            type="button"
            className="tm-btn tm-btn-ghost tm-btn-sm"
            onClick={controller.openFresh}
          >
            New terminal
          </button>
        )}
      </div>
    );
  }
  return (
    <div
      data-testid="cached-terminal"
      className="flex flex-wrap items-center gap-2 border-t border-line bg-surface-1 px-3 py-1 text-xs"
    >
      <output className="min-w-0 flex-1">
        Cached at {observedAt(at, nowMs)}. Input is locked until the host reconnects and sends a
        fresh screen. {notice}
      </output>
      {connection && canOpen && connection.kind !== "connecting" && (
        <button
          type="button"
          className="tm-btn tm-btn-ghost tm-btn-sm"
          onClick={() => controller.reconnectNow()}
        >
          Reconnect host
        </button>
      )}
      {retrying && (
        <button
          type="button"
          className="tm-btn tm-btn-ghost tm-btn-sm"
          onClick={() => controller.stopReconnecting()}
        >
          Cancel reconnect
        </button>
      )}
      {controller.openFresh && canOpen && (
        <button
          type="button"
          className="tm-btn tm-btn-ghost tm-btn-sm"
          onClick={controller.openFresh}
        >
          New terminal
        </button>
      )}
    </div>
  );
}

function cachedConnectionText(link: Extract<TerminalStatus, { kind: "cached" }>["link"]): string {
  if (link?.kind === "removed") return "The saved host was removed.";
  if (link?.kind !== "status") return "The previous connection was lost.";
  if (link.connection.kind === "connected") {
    const issue = runtimeIssue(link.runtime);
    return issue ? sentence(issue) : "The previous session has not been verified.";
  }
  if (link.connection.kind === "disabled") return "This host is disabled.";
  return sentence(connectionDetail(link.connection));
}

function sentence(text: string): string {
  return text.endsWith(".") ? text : `${text}.`;
}

/**
 * The completion list, under the cursor's cell. The keys stay in the
 * terminal, which moves the selection; a click takes an entry.
 */
function CompletionList({
  controller,
  completion,
}: {
  controller: TerminalController;
  completion: CompletionState;
}) {
  const cell = controller.cellSize();
  const start = Math.max(0, (completion.column - completion.current.length) * cell.width);
  return (
    // A layer padded like the host starts where the cells do.
    <div className={`pointer-events-none absolute inset-x-0 top-0 z-10 ${HOST_PAD}`}>
      <div className="relative">
        <ul
          aria-label="Completions"
          data-testid="completion"
          className="pointer-events-auto absolute max-h-64 min-w-48 overflow-auto rounded-lg border border-line-strong bg-surface-2 p-1 font-mono text-xs shadow-lg"
          style={{
            // Under the word, but never past the right edge: near it, the list
            // shifts left to keep its 12rem, and it is never wider than the view.
            left: `min(${start}px, max(0px, 100% - 12rem))`,
            maxWidth: `calc(100% - min(${start}px, max(0px, 100% - 12rem)))`,
            top: (completion.row + 1) * cell.height,
          }}
        >
          {completion.items.map((item, index) => (
            <li key={`${item.kind}:${item.name}`}>
              <button
                type="button"
                tabIndex={-1}
                data-selected={index === completion.selected}
                className={`flex w-full gap-3 rounded px-2 py-0.5 text-left ${
                  index === completion.selected
                    ? "bg-accent-soft text-foreground"
                    : "hover:bg-surface-3"
                }`}
                onMouseDown={(event) => {
                  event.preventDefault();
                  controller.acceptCompletion(index);
                  controller.focus();
                }}
              >
                <span className="shrink-0">{item.name}</span>
                {item.description && (
                  <span className="min-w-0 truncate text-faint">{item.description}</span>
                )}
              </button>
            </li>
          ))}
        </ul>
      </div>
    </div>
  );
}
