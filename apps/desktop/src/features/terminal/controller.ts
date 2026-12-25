// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type PaneAttention, ACTIVITY_RANK } from "./activity.ts";
import { composing } from "@/design/focus.ts";
import { agentKeyId, type AgentKeyView } from "@/ipc/agents.ts";
import type { ConversationSpec } from "@/ipc/workspaces.ts";
import { MAX_PATH_BYTES } from "@/ipc/projects.ts";
import { FitAddon } from "@xterm/addon-fit";
import { Unicode11Addon } from "@xterm/addon-unicode11";
import { WebLinksAddon } from "@xterm/addon-web-links";
import type { WebglAddon } from "@xterm/addon-webgl";
import { type IDisposable, type IMarker, type ITheme, Terminal } from "@xterm/xterm";

import { SerializeAddon } from "@xterm/addon-serialize";

import { snapshot } from "@/features/recording/snapshot.ts";
import type { RecordingView } from "@/ipc/recordings.ts";
import { describePort } from "@/ipc/serial.ts";
import { sessionHost } from "@/features/workspace/session-place.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import {
  type AgentStartView,
  type AnswerSpec,
  type ClipboardAccess,
  type ClipboardGateClient,
  type ErrorClassView,
  type ErrorCode,
  type GridSize,
  type HostLinkClient,
  type LinkView,
  type PromptKind,
  type SessionClient,
  SessionCommandError,
  sessionKind,
  type SessionSpec,
  type SettingView,
  type TerminalSession,
  type TerminalLooks,
} from "@/ipc/index.ts";
import type { AttachedState, ScreenAbove, SessionEvents, ShellStateView } from "@/ipc/sessions.ts";

import { ACK_THRESHOLD_BYTES, AckBatcher } from "./ack-batcher.ts";
import {
  type ConfigFeed,
  type TerminalConfig,
  fixedFeed,
  planConfig,
  startOptions,
  takeConfig,
} from "./config.ts";
import { atSecretPrompt, isPasswordPrompt, leftSecretPrompt } from "./screen-line.ts";
import type { AutomaticAdmission } from "./auto-input.ts";
import { CommandRecorder, type RecordedCommand } from "./recorder.ts";
import type { ZmodemHub, ZmodemState } from "./zmodem.ts";
import { TaskPortDiagnostics, type TaskPortChecker } from "./task-port-diagnostic.ts";
import { sanitizeTitle } from "./title.ts";
import { ForegroundWatch, agentName } from "./foreground.ts";
import type { ObservedPane } from "@/features/agents/observed-store.ts";
import type { PaneDetectorView } from "@/ipc/sessions.ts";
import {
  BlockTracker,
  type CommandBlock,
  type LineMarker,
  lastLine,
  placeOf,
  runTime,
} from "./command-blocks.ts";
import { escapeTerm } from "./find.ts";
import { type FindColours, type MakeRunner, TerminalFind } from "./find-session.ts";

import { MarkCounter, type MarkSegment, ShellMarks } from "./shell-marks.ts";
import type { FullOutputSpec } from "@/ipc/command-outputs.ts";
import {
  historySuffix,
  suggestionWord,
  type HistorySuggestionSource,
} from "@/features/complete/history-suggestion.ts";
import { MAX_SUGGESTIONS, type Suggestion, stableSuggestions } from "@/features/complete/match.ts";
import { tokenize } from "@/features/complete/tokenize.ts";
import {
  directoryReport,
  matchesAuthority,
  pathQuery,
  pathSuggestions,
  type DirectoryReport,
  type PathSource,
} from "@/features/complete/path-suggestions.ts";
import { COMMANDS, loadSpec } from "@/features/complete/specs.ts";
import { startUnannouncedCompositions } from "./ime.ts";
import { InputQueue, binaryStringToBytes } from "./input-queue.ts";
import { asksToOpen, isOpenableLink } from "./links.ts";
import { type Lane, type OutputScheduler, outputScheduler } from "./output-scheduler.ts";
import {
  MAX_OSC52_PAYLOAD,
  type PasteRequest,
  asPaste,
  defusePaste,
  isMultiLinePaste,
  parseOsc52,
  pasteBody,
  pasteLineCount,
  pastedText,
} from "./paste.ts";
import {
  type RendererPreference,
  chooseRenderer,
  isWebKitGtk,
  isWindowsAutoRenderer,
  isWindowsBasicRenderDriver,
  windowsAdapterName,
} from "./renderer.ts";
import { hardenParser } from "./repeat-guard.ts";
import { TextareaPin } from "./textarea-pin.ts";
import { webglBudget } from "./webgl-budget.ts";
import { syncViewport } from "./viewport-sync.ts";
import { optimizeWebKitScrollback } from "./webkit-scrollback.ts";
import { type HighlightSource, Highlighter } from "./highlighter.ts";

/** What xterm.js sends back for a program's query (DA, DSR, OSC colours, DECRQM). */
const TERMINAL_REPLY =
  // oxlint-disable-next-line no-control-regex -- terminal replies are control sequences
  /^(?:\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)|\u001bP[^\u001b]*\u001b\\|\u001b\[\??\d+;\d+R|\u001b\[[?>]?[\d;]*c|\u001b\[\??\d+;\d+\$y|\u001b\[0n)$/u;

/** Where automatic input goes: sent through its admission, or dropped. */
interface Delivery {
  send(data: string): Promise<boolean>;
  drop(): void;
}

/** Whether a saved host is tagged `prod`, as it changes. A visual cue only. */
export interface ProdMark {
  prod(): boolean;
  subscribe(listener: () => void): () => void;
}

interface PendingCompletion {
  result?: Promise<boolean>;
  /** Whether the keys typed while it waited were sent after it. */
  released?: Promise<boolean>;
  follow: (() => void)[];
}

/**
 * Sends an accepted completion. `validated` settles with whether the suffix
 * reached this pane's shell at the prompt it was accepted for: the result
 * peers wait on.
 */
type AcceptListener = (
  data: string,
  valid: () => boolean,
  deliver: () => void,
  validated: Promise<boolean>,
) => Promise<boolean> | undefined;

/** The completion list a pane shows, at the cursor's cell. */
/** A finished command under the pointer, in rows of the visible screen. */
export interface BlockView {
  readonly id: number;
  /** Rows from the top of the visible screen; negative above it. */
  readonly firstRow: number;
  readonly rows: number;
  readonly place: string;
  readonly time: string | undefined;
  readonly exit: number | undefined;
  readonly hasOutput: boolean;
  /** The command's whole output, kept with its history entry. */
  readonly fullOutput?: FullOutputSpec;
}

interface BlockCopyFeedback {
  readonly attempt: number;
  readonly id: number;
  readonly part: "command" | "output";
  readonly result: "copied" | "blank" | "failed";
}

/** Pane kinds that run a shell, whose marked commands form blocks. */
const SHELL_KINDS: ReadonlySet<SessionSpec["kind"]> = new Set(["local", "host", "mosh", "telnet"]);
/** Pane kinds whose commands' full output may be kept (ADR 0048); the backend decides. */
const OUTPUT_KINDS: ReadonlySet<SessionSpec["kind"]> = new Set(["local", "host", "telnet"]);
/** Kept outputs a pane remembers for its blocks, as many as it keeps blocks. */
const MAX_KEPT_OUTPUTS = 500;

export interface CompletionState {
  items: Suggestion[];
  /** The line as it was read when the list opened. */
  line: string;
  selected: number;
  /** The word being completed, as typed. */
  current: string;
  column: number;
  row: number;
}

interface PathEdit {
  before: string;
  kept: number;
  key: Promise<CryptoKey | undefined>;
  ready: Promise<boolean>;
  prefixes: Uint8Array<ArrayBuffer>;
  // Per pending code point, the maximum columns it can leave blank after Backspace.
  addedCells: number[];
  erased: number;
  clearedAt?: { row: number; column: number };
  changed: boolean;
  longestEcho: number;
  endingErase: boolean;
  queued: number;
  invalid: boolean;
}

const PATH_BLOCK = 16;
const MAX_PATH_EDIT = 4096;
const PATH_ORIGIN = new Uint8Array(PATH_BLOCK);

function pathEchoKey(): Promise<CryptoKey | undefined> {
  try {
    return crypto.subtle
      .generateKey({ name: "AES-CBC", length: 128 }, false, ["encrypt"])
      .catch(() => undefined);
  } catch {
    // Plain HTTP and restricted webviews may lack SubtleCrypto. Keyboard delivery stays available.
    return Promise.resolve(undefined);
  }
}

// Each encrypted block commits to the entire prefix through that code point, using a
// new non-extractable, encrypt-only key for this lookup. Backspace can rewind without
// retaining input text. A multi-character input takes one provider call.
function pathBlocks(text: string): Uint8Array<ArrayBuffer> {
  const chars = Array.from(text);
  const bytes = new Uint8Array(chars.length * PATH_BLOCK);
  const view = new DataView(bytes.buffer);
  for (let i = 0; i < chars.length; i++) view.setUint32(i * PATH_BLOCK, chars[i]!.codePointAt(0)!);
  return bytes;
}

function appendPathEdit(edit: PathEdit, text: string): void {
  if (edit.queued >= 64) {
    edit.invalid = true;
    return;
  }
  edit.queued++;
  const bytes = pathBlocks(text);
  const at = edit.addedCells.length * PATH_BLOCK;
  for (const char of text) edit.addedCells.push(char.charCodeAt(0) < 128 ? 1 : 2);
  edit.ready = edit.ready
    .then(async (ready) => {
      const key = await edit.key;
      if (!ready || !key) return false;
      const iv = at === 0 ? PATH_ORIGIN : edit.prefixes.subarray(at - PATH_BLOCK, at);
      const output = await crypto.subtle.encrypt({ name: "AES-CBC", iv }, key, bytes);
      const end = at + bytes.length;
      if (edit.prefixes.length < end) {
        const grown = new Uint8Array(
          Math.min(MAX_PATH_EDIT * PATH_BLOCK, Math.max(end, edit.prefixes.length * 2)),
        );
        grown.set(edit.prefixes);
        edit.prefixes = grown;
      }
      // The provider appends a padding block; only the data blocks describe prefixes.
      edit.prefixes.set(new Uint8Array(output, 0, bytes.length), at);
      return true;
    })
    .catch(() => false)
    .finally(() => {
      edit.queued--;
    });
}

async function matchesPathSuffix(edit: PathEdit, suffix: string): Promise<boolean> {
  const bytes = pathBlocks(suffix);
  if (bytes.length !== edit.addedCells.length * PATH_BLOCK) return false;
  const key = await edit.key;
  if (!key || !(await edit.ready)) return false;
  const result = await crypto.subtle.encrypt({ name: "AES-CBC", iv: PATH_ORIGIN }, key, bytes);
  const end = bytes.length;
  const last = new Uint8Array(result, end - PATH_BLOCK, PATH_BLOCK);
  return last.every((value, i) => value === edit.prefixes[end - PATH_BLOCK + i]);
}

/** What a pane shows about filling a password; see `TerminalController.getFill`. */
type FillState =
  /** The login identity's name (`null` while the vault is locked) and `user@address`. */
  | { readonly kind: "offer"; readonly identity: string | null; readonly login: string }
  /** The host showed what the last fill typed: it may not have asked for a password. */
  | { readonly kind: "echoed"; readonly line: string }
  /** Why the last fill did not happen. */
  | { readonly kind: "failed"; readonly message: string; readonly line: string };

/** How long after a fill the line is looked at for an echo, in ms. */
const ECHO_CHECK_MS = 400;
/** How long a prompt line must stand before it is offered, in ms. */
const OFFER_MS = 60;
/** Characters of the cursor's line a prompt is looked for in. */
const TAIL = 256;
import { type FiredBatch, type TriggerSource, TriggerWatcher } from "./trigger-watcher.ts";

/** Delay before retrying an acknowledgement whose IPC call failed. */
const ACK_RETRY_MS = 100;
export type TerminalStatus =
  | { kind: "starting" }
  | { kind: "running" }
  | {
      kind: "cached";
      since: number;
      link: LinkView | undefined;
      error: string | undefined;
      /** It was kept on its host, so it did not end with a connection. */
      kept?: true;
    }
  /** Its program goes on, on a host that cannot be reached for now. */
  | { kind: "away"; since: number; link: LinkView | undefined; error: string | undefined }
  | { kind: "exited"; code: number | null; lost?: true }
  | {
      kind: "failed";
      message: string;
      code: ErrorCode | undefined;
      /** For a failed connect, its class of spec 4.3 as the backend named it. */
      errorClass?: ErrorClassView;
      /** The screen holds the lost session's work. */
      afterLoss?: boolean;
      projectFolder?: true;
      /**
       * A saved-host agent whose SSH connection dropped: its process may
       * still run, unverified. Only the person starts a new one.
       */
      agentLost?: true;
    };

/** An inaccessible project folder prevents starting a restored pane in another directory. */
export class RestoreFolderError extends Error {}

// xterm emits this event synchronously before public onData for keyboard input
// and paste. Without the event, keep every input locked until open resolves.
function observeUserInput(terminal: Terminal, onInput: () => void): boolean {
  const core: unknown = Reflect.get(terminal, "_core");
  if (typeof core !== "object" || core === null || !("coreService" in core)) return false;
  const service = core.coreService;
  if (!hasUserInputEvent(service)) return false;
  service.onUserInput(onInput);
  return true;
}

/** Only the view knows whether it has the focus, so it always says so itself. */
function isFocusReport(data: string): boolean {
  return data === "\u001b[I" || data === "\u001b[O";
}

function hasUserInputEvent(service: unknown): service is {
  onUserInput: (listener: () => void) => void;
} {
  return (
    typeof service === "object" &&
    service !== null &&
    "onUserInput" in service &&
    typeof service.onUserInput === "function"
  );
}

/** The shell iTerm2's integration names itself as (OSC 1337), bounded. */
function integratedShell(data: string): string | undefined {
  return data.length <= 96
    ? /^ShellIntegrationVersion=[0-9]+;shell=([a-zA-Z0-9_-]+)$/u.exec(data)?.[1]
    : undefined;
}

/** Observe each rendered run before the next parser operation can edit it.
 * xterm 6 exposes only a batch-level onWriteParsed. Its buffer service
 * also reports wraps that WebKit viewport sync coalesces. */
function observeHistory(
  terminal: Terminal,
  recorder: CommandRecorder,
  scroll: () => void,
  live: () => boolean,
): void {
  const core: unknown = Reflect.get(terminal, "_core");
  const service: unknown = core && typeof core === "object" && Reflect.get(core, "_bufferService");
  if (
    service &&
    typeof service === "object" &&
    "onScroll" in service &&
    typeof service.onScroll === "function"
  )
    service.onScroll(scroll);
  else terminal.onScroll(scroll);

  const handler: unknown = core && typeof core === "object" && Reflect.get(core, "_inputHandler");
  if (
    handler &&
    typeof handler === "object" &&
    "print" in handler &&
    typeof handler.print === "function"
  ) {
    const print = handler.print.bind(handler);
    handler.print = (data: Uint32Array, start: number, end: number) => {
      // A checkpoint is painted, not printed by a command.
      if (!live()) {
        print(data, start, end);
        return;
      }
      recorder.beforePrint();
      print(data, start, end);
      recorder.printed(end - start, terminal.cols);
    };
  } else recorder.disableEchoTracking();
}

const CANCEL: AnswerSpec = { kind: "cancel" };

/** Hands `request` out once: a copied spec never starts a second process. */
function once(request: AgentStartView): () => AgentStartView | undefined {
  let pending: AgentStartView | undefined = request;
  return () => {
    const first = pending;
    pending = undefined;
    return first;
  };
}
/** A shell of This computer in Home. */
const LOCAL: SessionSpec = { kind: "local", project: "home" };

/** Quiet status bar notice shown when an OSC 52 clipboard request was denied. */
interface ClipboardBlocked {
  readonly sessionId: string;
  readonly hostId: string | null;
  readonly access: ClipboardAccess;
  readonly count: number;
}

type Listener = () => void;

/**
 * One terminal and the session behind it, independent of React.
 *
 * Views attach and detach; they never open or close the session. A pane can
 * move between tabs or splits, which remounts its view, without killing the
 * shell or losing the screen. The session opens on the first attach, once the
 * grid size is known, and closes only on `dispose`.
 *
 * Output bytes go from the session channel straight into xterm.js. Only the
 * coarse status is observable state.
 */
/**
 * Ends a stream's escape and link, leaves the alternate screen, and turns
 * off the modes a session sets: soft reset (margins, origin, insert mode),
 * mouse reports, application cursor keys and bracketed paste.
 */
function plainModes(terminal: Terminal): string {
  // Leaving the alternate screen also restores the cursor saved on
  // entering it; on the normal screen that would jump to the top.
  const alternate = terminal.buffer.active.type === "alternate" ? "\u001b[?1049l" : "";
  return `\u0018\u001b]8;;\u0007${alternate}\u001b[!p\u001b[?1000l\u001b[?1002l\u001b[?1003l\u001b[?1006l\u001b[?1l\u001b[?2004l`;
}

/**
 * `raw`, typed while the terminal was reset to be painted, as it sends the
 * same keys or paste in the modes it has now.
 */
function encodedFor(raw: string, modes: Terminal["modes"]): string {
  // oxlint-disable-next-line no-control-regex -- a cursor key starts with one
  const key = /^\u001b[[O]([A-DFH])$/u.exec(raw)?.[1];
  if (key) return `\u001b${modes.applicationCursorKeysMode ? "O" : "["}${key}`;
  const pasted = pastedText(raw);
  if (pasted !== undefined) return asPaste(pasted, modes.bracketedPasteMode);
  // Only Alt+Enter sends a line break and more: the rest was pasted, and must
  // not run, whatever it starts with.
  if (raw.length > 1 && /[\r\n]/u.test(raw) && raw !== "\u001b\r")
    return defusePaste(asPaste(raw, modes.bracketedPasteMode));
  return raw;
}

/** Characters of scrollback written at once: a few frames' work. */
const ROWS_PIECE = 256 * 1024;
/** The most scrollback that waits to be painted, in characters. */
const MOST_ROWS = 32 * 1024 * 1024;

/** The rows for a checkpoint that takes the place of `last`, painted or not. */
function joinAbove(
  last: { above: ScreenAbove | undefined; writing: boolean } | undefined,
  next: ScreenAbove | undefined,
): ScreenAbove | undefined {
  if (!next || next.fresh || !last?.above || last.writing) return next;
  const rows = last.above.rows + next.rows;
  if (rows.length <= MOST_ROWS) return { fresh: last.above.fresh, rows };
  // A host sends pictures faster than they are painted: the newest lines stay.
  const cut = rows.length - MOST_ROWS;
  return { fresh: last.above.fresh, rows: rows.slice(rows.indexOf("\n", cut) + 1 || cut) };
}

/**
 * The passive observer's view of the panes (ADR 0051), as the desktop's
 * `ObservedAgentsStore` gives it: which detector owns a session's pane, and
 * the run or badge the pane shows. Read only.
 */
interface PaneObserver {
  /** False once stopped: a rollback to the legacy path. */
  readonly active: boolean;
  detector(sessionId: string): Promise<PaneDetectorView | null>;
  pane(sessionId: string): ObservedPane | undefined;
  subscribe(listener: () => void): () => void;
}

export class TerminalController {
  readonly terminal: Terminal;
  /** Set only on the quiet pane while the terminal benchmark measures a probe. */
  benchmarkOutput:
    | {
        received: (data: Uint8Array, messageIndex?: number) => void;
        parsed: (chunk: Uint8Array) => void;
      }
    | undefined;
  #phoneInput: { accepted: (() => void) | undefined } | undefined;
  #answeredQuestion:
    | { session: string; agent: string; revision: string; status: "pending" | "accepted" }
    | undefined;

  /** Phone controls name a single recipient, including when broadcast is active. */
  inputToPane(data: string, paste = false, accepted?: () => void): void {
    if (this.#status.kind !== "running" || this.inputLocked) return;
    this.#phoneInput = { accepted };
    try {
      if (paste) this.terminal.paste(data);
      else this.terminal.input(data, true);
    } finally {
      this.#phoneInput = undefined;
    }
  }
  questionAnswerStatus(key: AgentKeyView, revision: string): "pending" | "accepted" | undefined {
    const answered = this.#answeredQuestion;
    return answered &&
      answered.session === this.sessionId &&
      answered.revision === revision &&
      answered.agent === agentKeyId(key)
      ? answered.status
      : undefined;
  }

  /** Remember pending and accepted answers across phone navigation. A refusal permits retry. */
  answerQuestion(key: AgentKeyView, revision: string, hotkey: string): Promise<boolean> {
    const session = this.#session;
    if (
      !session?.answerQuestion ||
      this.#status.kind !== "running" ||
      this.inputLocked ||
      this.questionAnswerStatus(key, revision)
    )
      return Promise.resolve(false);
    const question = {
      session: session.id,
      agent: agentKeyId(key),
      revision,
      status: "pending" as const,
    };
    this.#answeredQuestion = question;
    this.#notify();
    return new Promise((resolve) =>
      this.#input.push({
        kind: "automatic",
        write: async () => {
          if (this.#session !== session || this.inputLocked || !session.answerQuestion)
            return false;
          await session.answerQuestion(key, revision, hotkey);
          return true;
        },
        finish: (sent) => {
          if (this.#answeredQuestion === question) {
            this.#answeredQuestion = sent ? { ...question, status: "accepted" } : undefined;
            this.#notify();
          }
          resolve(sent);
        },
      }),
    );
  }
  /** What the session opens; an agent's spec gains its key once it started. */
  #spec: SessionSpec;
  readonly #sessions: SessionClient;
  readonly #hostLinks: HostLinkClient | undefined;
  readonly #savedLinkHost: string | undefined;
  readonly openFresh: (() => void) | undefined;
  readonly restoredLocal: boolean;
  readonly chooseFolder: (() => void) | undefined;
  readonly changeSavedFolder: ((path: string) => string | undefined) | undefined;
  readonly #checkRestoreFolder: (() => Promise<void>) | undefined;
  /** Resumes the saved conversation after this pane's own session has ended. */
  readonly resumeConversation: (() => void) | undefined;
  readonly #specChanged: (() => void) | undefined;

  readonly #leftRunning: (() => void) | undefined;

  /** Nobody could say whether the session it was made for runs. */
  #unsure = false;
  readonly #specListeners = new Set<Listener>();
  /** Settles once this terminal's session is closed; at once when it had none. */
  closed: Promise<void> = Promise.resolve();
  #openGate: Promise<unknown> | undefined;
  /** The close this terminal waited for before it opened, whether it has opened or not. */
  #heldUntil: Promise<unknown> | undefined;
  /** The open in flight, settled once it ended and, if it was stale, was closed. */
  #inflight: Promise<unknown> | undefined;
  #stopLink: (() => void) | undefined;
  #link: LinkView | undefined;
  /** Since when the host of a session that goes on there is out of reach. */
  #awaySince: number | undefined;
  #linkError: string | undefined;

  readonly #fit = new FitAddon();
  readonly #acks = new AckBatcher(ACK_THRESHOLD_BYTES);
  /** Output on its way to xterm.js, parsed in turns shared with other panes. */
  readonly #output: Lane;
  readonly #input: InputQueue;
  readonly #listeners = new Set<Listener>();
  readonly #openLink: ((url: string) => void) | undefined;
  readonly #mac: boolean;
  #integratedShell: string | undefined;
  #accepting: PendingCompletion | undefined;
  #onAccept: AcceptListener | undefined;
  #onInput: ((data: string) => void) | undefined;

  #onLater: (() => (data: string) => void) | undefined;
  /** Whether the pane is on screen; what happens then is seen. */
  #watched = true;
  /** When output or input last passed through this pane, by `Date.now()`. */
  #lastInteractionAt = Date.now();
  /** Agent sleep stopped this pane's agent, which has not resumed (spec 10-R10). */
  #sleeping = false;
  #activity: PaneAttention = "idle";
  #recording: RecordingView | undefined;
  #serialize: SerializeAddon | undefined;
  /** Counts opens; an open's callbacks act only while it is the latest. */
  #openEpoch = 0;
  #openingAbort: AbortController | undefined;
  /** The open in progress follows a lost session, whose screen stays. */
  #afterLoss = false;
  /** Bytes of the current session given to xterm, and those it parsed. */
  #sessionWritten = 0;
  #sessionParsed = 0;
  #finalOutput: { bytes: number; finish: () => void } | undefined;
  /** An exit that came while the checkpoint before it is painted. */
  #exitAfterReplay: (() => void) | undefined;
  #orderedGrid = false;
  #pendingGrids = 0;
  #screenGap = false;
  /** The session's keeper answers the program; this terminal only shows it. */
  #answered = false;
  #screenEpoch = 0;
  #checkpointUnavailable = false;
  #lastPhysicalGrid: GridSize | undefined;
  #checkpointWriting = false;
  #checkpointPrefix: Uint8Array | undefined;
  #screenReplay:
    | {
        size: GridSize;
        contents: string;
        /** Scrollback that comes before it. */
        above: ScreenAbove | undefined;
        writing: boolean;
        prefix: Uint8Array;
        /** Output the checkpoint includes: the session's bytes up to here. */
        at: number;
        following: (Uint8Array | GridSize)[];
        bytes: number;
      }
    | undefined;
  /** A session that runs already, for the next open to show instead of starting one. */
  #adopt: string | undefined;
  /** The session a new shell takes the place of, which may still run. */
  #replaced: string | undefined;
  /**
   * That session is on its way with its screen. What is typed waits for both,
   * so none of it is lost and none goes to another one.
   */
  #unshown = false;
  /** Its first screen is there. */
  #painted = false;
  /** What the shell said before the checkpoint that is on its way. */
  #attached: AttachedState | undefined;
  /** Where the mark being read again was made; unset for a mark that arrives now. */
  #replayed: { at: readonly [row: number, col: number] | null; ageMs: number } | undefined;
  /**
   * Marks of the shell's own screen that wait for a full-screen program to
   * leave: xterm marks no line of a screen that is not shown.
   */
  #lateMarks: { shell: ShellStateView; placed: boolean } | undefined;
  /** The checkpoint on its way only adds the scrollback: typing goes on. */
  #adding = false;
  /** What was typed while it was painted, here or from elsewhere, in order. */
  #typedMeanwhile: { type: () => void; drop?: () => void }[] = [];
  /** The session that ended here. The backend keeps its screen until this closes it. */
  #ended: TerminalSession | undefined;
  /** The offset after the last output received, in all the session printed. */
  #receivedEnd = 0;
  #gridPending: (Uint8Array | GridSize)[] = [];
  #gridHead = 0;
  /**
   * The request this pane's plain agent was started with. Kept here, never in
   * the spec a split or a retry copies, for an explicit fresh launch only.
   */
  #agentRequest: AgentStartView | undefined;
  /** Set while a pointer event is being handled, so its keys stay here. */
  #fromPointer = false;
  /** What the shell's OSC 133 marks say. */
  readonly #marks: ShellMarks;
  readonly #taskPorts = new TaskPortDiagnostics(() => this.#notify());
  getTaskPortConflict = this.#taskPorts.getNotice;
  /** Commands and their output, from the same marks. */
  readonly #blocks: BlockTracker;
  /**
   * Numbers the session's commands from its first byte, whatever the
   * settings, as the backend does: a recorded command claims its full
   * output by this number (ADR 0048). Made anew with each session.
   */
  #outputCounter = new MarkCounter();
  /** Each kept full output, by the open it came from and its command's number. */
  readonly #keptOutputs = new Map<string, FullOutputSpec>();
  readonly #watchOutputs: ((session: string, size: GridSize) => void) | undefined;
  readonly #openOutput: ((output: FullOutputSpec, title: string) => void) | undefined;
  /** The id of the block a jump chose. */
  #chosen: number | undefined;
  readonly #chosenListeners = new Set<() => void>();
  readonly #suggestions: HistorySuggestionSource | undefined;
  readonly #paths: PathSource | undefined;
  #directoryReportsAllowed = true;
  #nextDirectory: DirectoryReport | undefined;
  #promptDirectory: DirectoryReport | undefined;
  /**
   * The folder the last prompt reported. Unlike the prompt's own folder it
   * stays while a command runs, so what follows the shell does not flicker
   * back and forth with every command.
   */
  #shellFolder: DirectoryReport | undefined;
  #initialDirectoryHost: string | undefined;
  #firstDirectoryPrompt = true;
  #directoryStartInput = 0;
  #completionRequest = 0;
  #readingDirectory:
    | {
        directory: DirectoryReport;
        key: string;
        current: () => boolean;
        edit?: PathEdit;
        result: ReturnType<PathSource["list"]>;
      }
    | undefined;
  #checkPathEcho: (() => void) | undefined;
  #completionErased = 0;
  #pathStillCurrent: (() => boolean) | undefined;
  #stopSuggestions: (() => void) | undefined;
  #suggestRevision = 0;
  #suggestCache:
    | {
        host: string;
        prompt: object;
        data: Promise<{ history: readonly string[]; snippets: readonly string[] }>;
      }
    | undefined;
  #ghost:
    | { host: string; prompt: object; line: string; rest: string; dispose: () => void }
    | undefined;
  #completion: CompletionState | undefined;
  #completionPrompt: ShellMarks["promptMarker"];
  #status: TerminalStatus = { kind: "starting" };
  #title = "";
  /**
   * An agent CLI typed in a plain local shell, for its tab's mark: the
   * legacy detector, which the pane keeps unless the observer or the
   * managed path owns its session.
   */
  #foreground: ForegroundWatch | undefined;
  /** The passive observer's runs and badges (ADR 0051), when the window has them. */
  #paneObserver: PaneObserver | undefined;
  /**
   * Which detector owns the current session's pane: exactly one at a time.
   * `pending` while the claim is read, when the legacy watch waits.
   */
  #owner: "legacy" | "pending" | "observer" | "managed" = "legacy";
  /** Enter was sent while the claim was read: the legacy watch looks once it owns the pane. */
  #pokedWhilePending = false;
  #stopObserving: (() => void) | undefined;
  #session: TerminalSession | undefined;
  #watchSize: GridSize | undefined;
  #desktopControl:
    | { local: boolean; revision: number; pending?: boolean; error?: string }
    | undefined;
  #opening = false;
  #startupClipboard: string[] = [];
  #startupClipboardBytes = 0;
  #coalescedClipboard = 0;
  #clipboardSkipped: { sessionId: string; count: number } | undefined;
  getClipboardSkipped = () => this.#clipboardSkipped;

  #clipboardWriterEpoch: number | undefined;
  // xterm parses asynchronously. Its callbacks consume scheduler chunks in write order.
  #lastSubmittedEpoch: number | undefined;
  readonly #submissionEpochs: { epoch: number; bytes: number }[] = [];
  readonly #outputEpochs: { epoch: number; bytes: number }[] = [];
  /**
   * Settles when the current open does: with the session, or undefined if
   * it failed or the pane went away. Input waits on it instead of being
   * dropped, because the shell may need an answer before `open` returns:
   * Windows' ConPTY asks for the cursor position at startup and holds the
   * shell until xterm.js replies.
   */
  #opened: Promise<TerminalSession | undefined> = Promise.resolve(undefined);
  #settleOpened: ((session: TerminalSession | undefined) => void) | undefined;
  /**
   * Set by the first attach. A view that remounts after the session ended
   * must show the ended session, not quietly start a new one; only `retry`
   * opens again.
   */
  #started = false;
  readonly #recorder: CommandRecorder | undefined;
  readonly #highlighter: Highlighter | undefined;
  readonly #watcher: TriggerWatcher | undefined;
  /** Whether the saved host behind this terminal is tagged `prod`, for the visual cue. */
  readonly #prodMark: ProdMark | undefined;
  /** Pending multi-line paste confirmations and input queued behind them, oldest first. */
  #pasteQueue: (
    | {
        readonly kind: "paste";
        readonly request: PasteRequest;
        readonly data: string;
        readonly delivery?: Delivery;
        readonly broadcast?: () => void;
      }
    | {
        readonly kind: "input";
        readonly data: string;
        readonly delivery?: Delivery;
        readonly broadcast?: () => void;
      }
  )[] = [];
  /** Backend OSC 52 clipboard policy gate; absent means fail closed. */
  readonly #clipboardGate: ClipboardGateClient | undefined;
  readonly #onClipboardHostAllowed:
    | ((hostId: string, settings: readonly SettingView[]) => void)
    | undefined;
  /** Quiet mark when this session's OSC 52 request was dropped by policy. */
  #clipboardBlocked: ClipboardBlocked | undefined;
  /** Questions from the connect, oldest first; the view shows the first. */
  #prompts: { prompt: PromptKind; resolve: (answer: AnswerSpec) => void }[] = [];
  #disposed = false;
  /**
   * Parsed bytes not yet acknowledged to the backend: waiting for `open` to
   * resolve, for the ack in flight to finish, or for a retry after a failure.
   * Never dropped, because a lost acknowledgement can leave the session
   * paused for good.
   */
  #unacknowledged = 0;
  #ackInFlight = false;
  #ackRetry: ReturnType<typeof setTimeout> | undefined;
  #host: HTMLElement | undefined;
  #webgl: WebglAddon | undefined;
  readonly #checkWindowsAdapter: boolean;
  /**
   * Set once this terminal gives up WebGL, after a context loss or an
   * eviction from the budget. It stays on the DOM renderer from then on:
   * loading a second WebGL addon into the same terminal renders nothing on
   * WebKitGTK.
   */
  #webglRetired = false;
  #webglLoading = false;
  #observer: ResizeObserver | undefined;
  /** Removes the IME fix; set once the terminal has its textarea. */
  #stopImeFix: (() => void) | undefined;
  /** Holds the textarea still during bulk output; set with the textarea. */
  #pin: TextareaPin | undefined;
  #frame = 0;
  /** What the Terminal settings said for this pane's host when it last changed. */
  #config: TerminalConfig;
  readonly #feed: ConfigFeed;
  readonly #stopConfig: () => void;
  readonly #copy: ((text: string) => void) | undefined;
  readonly #writeBlockText: (text: string) => Promise<void>;
  #blockCopyAttempt = 0;
  #blockCopy: BlockCopyFeedback | undefined;
  readonly #ring: (() => void) | undefined;
  /**
   * The grid size the session last heard. Compared with the terminal's own
   * size, not with the host's: a remount refits the terminal before any
   * observer runs, and the session must still be told.
   */
  #sentSize: GridSize | undefined;

  constructor(
    sessions: SessionClient,
    options: {
      suggestions?: HistorySuggestionSource;
      paths?: PathSource;
      onCommandEnded?: () => void;
      taskPortChecker?: (folder: string) => TaskPortChecker | undefined;
      renderer?: RendererPreference;
      hostLinks?: HostLinkClient;
      openFresh?: () => void;
      restoredLocal?: boolean;
      chooseFolder?: () => void;
      changeSavedFolder?: (path: string) => string | undefined;
      checkRestoreFolder?: () => Promise<void>;
      spec?: SessionSpec;
      /**
       * A session to show instead of opening `spec`. Only while the backend
       * does not know it is `spec` opened.
       */
      adopt?: string;
      /** Opens a link the user Ctrl+clicked (Cmd+clicked on macOS). */
      openLink?: (url: string) => void;
      mac?: boolean;
      /** Shares parsing time with other panes; one per window by default. */
      output?: OutputScheduler;
      /** Whether the saved host behind this terminal is tagged `prod`. */
      prod?: ProdMark;
      /**
       * Where the commands this terminal runs are recorded; a record answers
       * with the command's full output when it was kept.
       */
      beginRecord?: () =>
        | ((entry: RecordedCommand) => Promise<FullOutputSpec | null> | void)
        | undefined;
      /** Asks the backend to keep this session's commands' full output. */
      watchOutputs?: (session: string, size: GridSize) => void;
      /** Shows a command's full output. */
      openOutput?: (output: FullOutputSpec, title: string) => void;
      /** The highlight rules for this pane's host, or the defaults. */
      highlights?: HighlightSource;
      /** The trigger rules for this pane's host, and what to do when one fires. */
      triggers?: { source: TriggerSource; fired: (batch: FiredBatch) => void };
      resumeConversation?: () => void;
      /**
       * Called when the spec this terminal opens changes by itself, as when a
       * created session becomes an attach of its key: what is kept of the
       * pane changes with it, though no tab or pane did.
       */
      specChanged?: () => void;
      /** Called after its tab closed when its session could not be ended: nobody could say whether it runs. */
      leftRunning?: () => void;
      /** Files hosts send with `sz`, or take with `rz`. */
      zmodem?: ZmodemHub;
      /** The Terminal settings for this pane's host; the shipped values without it. */
      config?: ConfigFeed;
      /** Puts text on the system clipboard, for Copy on select. */
      copy?: (text: string) => void;
      /** Copies a block through the clipboard writer shared by the workspace's panes. */
      writeBlockText?: (text: string) => Promise<void>;
      /** Plays the bell sound, for a host whose Bell setting is Sound. */
      ring?: () => void;
      /** Backend-enforced OSC 52 clipboard policy gate. */
      clipboardGate?: ClipboardGateClient;
      /** Where Find searches; a worker of its own by default. */
      findRunner?: MakeRunner;
      /** Called after a per-host clipboard allow persists updated host settings. */
      onClipboardHostAllowed?: (hostId: string, settings: readonly SettingView[]) => void;
      /** The passive observer's runs and badges; without it every pane keeps the legacy path. */
      observer?: PaneObserver;
    } = {},
  ) {
    this.#sessions = sessions;
    this.#zmodem = options.zmodem;
    this.#stopZmodem = options.zmodem?.subscribe(() => this.#notify());
    this.#spec = options.spec ?? LOCAL;
    this.#adopt = options.adopt;
    this.#paneObserver = options.observer;
    if (this.#spec.kind === "local") this.#foreground = this.#legacyWatch();
    this.#savedLinkHost = this.#spec.kind === "host" ? this.#spec.hostId : undefined;
    this.#hostLinks = options.hostLinks;
    this.openFresh = options.openFresh;
    this.restoredLocal = options.restoredLocal === true;
    this.chooseFolder = options.chooseFolder;
    this.changeSavedFolder = options.changeSavedFolder;
    this.#checkRestoreFolder = options.checkRestoreFolder;
    this.resumeConversation = options.resumeConversation;
    this.#watchOutputs = options.watchOutputs;
    this.#openOutput = options.openOutput;
    this.#specChanged = options.specChanged;
    this.#leftRunning = options.leftRunning;
    this.#openLink = options.openLink;
    this.#suggestions = options.suggestions;
    this.#paths = options.paths;
    this.#mac = options.mac ?? false;
    const renderer = options.renderer ?? "auto";
    const userAgent = globalThis.navigator?.userAgent ?? "";
    this.#checkWindowsAdapter = isWindowsAutoRenderer(renderer, userAgent);
    this.#webglRetired = chooseRenderer(renderer, userAgent) === "dom";
    this.#feed = options.config ?? fixedFeed();
    this.#config = this.#feed.current();
    // Only the DOM renderer draws ligatures.
    if (this.#config.ligatures) this.#webglRetired = true;
    this.#copy = options.copy;
    this.#writeBlockText =
      options.writeBlockText ?? ((text) => navigator.clipboard.writeText(text));
    this.#ring = options.ring;
    this.#clipboardGate = options.clipboardGate;
    this.#onClipboardHostAllowed = options.onClipboardHostAllowed;
    this.terminal = new Terminal({ allowProposedApi: true, ...startOptions(this.#config) });
    this.#stopConfig = this.#feed.subscribe(() => this.#configChanged());
    this.#output = (options.output ?? outputScheduler).lane(
      (chunk, parsed) => {
        const source = this.#submissionEpochs[0];
        if (source) {
          // Terminate any unfinished escape sequence from an older session
          // before xterm parses the first bytes belonging to its replacement.
          if (this.#lastSubmittedEpoch !== undefined && this.#lastSubmittedEpoch !== source.epoch)
            this.terminal.write(Uint8Array.of(0x18));
          this.#lastSubmittedEpoch = source.epoch;
          source.bytes -= chunk.byteLength;
          if (!source.bytes) this.#submissionEpochs.shift();
        }
        const data = this.#finishCheckpointPrefix(chunk);
        if (import.meta.env.VITE_TAUMINUS_BENCH === "1" && this.benchmarkOutput) {
          const trace = this.benchmarkOutput;
          this.terminal.write(data, () => {
            if (this.benchmarkOutput === trace) trace.parsed(chunk);
            parsed();
          });
        } else this.terminal.write(data, parsed);
      },
      (bytes) => {
        const first = this.#outputEpochs[0];
        if (first?.epoch === this.#openEpoch) {
          this.#sessionParsed += bytes;
          if (this.#finalOutput && this.#sessionParsed >= this.#finalOutput.bytes) {
            const { finish } = this.#finalOutput;
            this.#finalOutput = undefined;
            finish();
          }
          // A short-lived process can report exit before xterm finishes its diagnostic.
          if (
            this.#status.kind === "exited" &&
            this.#spec.kind === "plain-agent" &&
            this.outputSettled
          ) {
            this.#notify();
          }
        }
        if (first) {
          first.bytes -= bytes;
          if (!first.bytes) this.#outputEpochs.shift();
        }
        if (this.#gridPending.length && !this.#outputEpochs.length) this.#drainDisplay();
        if (this.#screenReplay && !this.#outputEpochs.length) this.#renderCheckpoint();
        this.#parsedBytes += bytes;
        const ready = this.#acks.add(bytes);
        if (ready > 0) {
          this.#acknowledge(ready);
        }
      },
      () => this.#mac && this.rendererKind === "dom",
    );
    this.terminal.loadAddon(this.#fit);
    this.terminal.loadAddon(new Unicode11Addon());
    // Plain URLs in the output, and OSC 8 hyperlinks a program declares.
    const hint = this.#mac ? "Cmd+click to open" : "Ctrl+click to open";
    this.terminal.loadAddon(
      new WebLinksAddon((event, url) => this.#activateLink(event, url), {
        hover: () => this.terminal.element?.setAttribute("title", hint),
        leave: () => this.terminal.element?.removeAttribute("title"),
      }),
    );
    this.terminal.options.linkHandler = {
      activate: (event, url) => this.#activateLink(event, url),
      hover: () => this.terminal.element?.setAttribute("title", hint),
      leave: () => this.terminal.element?.removeAttribute("title"),
      allowNonHttpProtocols: false,
    };
    this.terminal.unicode.activeVersion = "11";

    this.#input = new InputQueue(
      {
        writeText: (data) =>
          this.#withWritable(async (session) => {
            await session.write(data);
            if (session === this.#session && data.includes("\r")) this.#poke();
          }),
        writeBytes: (data) => this.#withWritable((session) => session.writeBytes(data)),
        fillPassword: (seen) =>
          this.#withWritable(async (session) => {
            if (!session.fillPassword) throw new Error("this session has no saved host");
            await session.fillPassword(seen);
          }, true),
      },
      ignoreEndedSession,
    );
    this.terminal.onTitleChange((title) => {
      if (this.#checkpointWriting) return;
      // Remote programs set the title; keep it short and printable.
      this.#title = sanitizeTitle(title);
      this.#notify();
    });
    hardenParser(this.terminal);
    this.#prodMark = options.prod;
    this.#highlighter = options.highlights
      ? new Highlighter(this.terminal, options.highlights)
      : undefined;
    this.#watcher = options.triggers
      ? new TriggerWatcher(this.terminal, options.triggers.source, options.triggers.fired)
      : undefined;
    this.terminal.parser.registerCsiHandler({ final: "K" }, (params) => {
      const listing = this.#readingDirectory;
      if (
        params.length === 1 &&
        params[0] === 0 &&
        listing?.edit?.endingErase &&
        listing.current()
      ) {
        const screen = this.terminal.buffer.active;
        const row = screen.baseY + screen.cursorY;
        const column = screen.cursorX;
        // Observe the occupied cells before xterm clears them, even when the entire
        // redraw arrives in one SSH chunk. An EL at an already empty cursor proves nothing.
        const tail = screen.getLine(row)?.translateToString(true, column);
        // trimRight removes untouched cells but preserves explicitly printed spaces.
        if (screen.type === "normal" && tail) {
          listing.edit.clearedAt = { row, column };
        }
      }
      return false;
    });
    this.terminal.onWriteParsed(() => {
      this.#checkFill();
      const listing = this.#readingDirectory;
      if (listing?.edit && listing.current()) {
        const line = this.#completionLine(listing.edit.erased);
        if (line !== undefined) {
          listing.edit.longestEcho = Math.max(listing.edit.longestEcho, line.length);
          if (line !== listing.edit.before) listing.edit.changed = true;
        }
      }
      this.#checkPathEcho?.();
    });
    const beginRecord = options.beginRecord;
    this.#recorder = beginRecord
      ? new CommandRecorder({
          screen: () => this.terminal.buffer.active,
          mark: (offset) => this.terminal.registerMarker(offset),
          beginRecord: () => this.#beginRecord(beginRecord),
          now: () => Date.now(),
        })
      : undefined;
    if (this.#recorder)
      observeHistory(
        this.terminal,
        this.#recorder,
        () => this.#recorder?.scroll(this.#config.scrollback),
        () => !this.#checkpointWriting,
      );
    // Shell integration (OSC 133): where prompts, commands, and output start,
    // and how each command ended. Other handlers still see the sequence.
    const mark = () => {
      const at = this.#markCell();
      return at && this.terminal.registerMarker(at.row - this.#cursorRow());
    };
    const cursorX = () => this.#markCell()?.col ?? 0;
    this.#marks = new ShellMarks(mark, cursorX);
    this.#blocks = new BlockTracker({
      mark: (edge) => {
        const at = this.#markCell();
        return at && markBlockCell(this.terminal, edge, at);
      },
      cursorX,
      now: () => Date.now() - (this.#replayed?.ageMs ?? 0),
      commandText: (command, x, until) =>
        this.#bufferText(command.line, x, until ? until.line : command.line + 1),
    });
    this.find = new TerminalFind(
      this.terminal,
      {
        hasStickyHeader: () => this.stickyBlock() !== undefined,
        pickBlock: () => this.#findBlock(),
        // From the typed command to where the shell said it ended, as Copy takes them.
        blockRange: (id) => {
          if (this.terminal.buffer.active.type !== "normal") return undefined;
          const block = this.#blocks.blocks.find((b) => b.id === id);
          return (
            block && {
              from: block.command.line,
              fromX: block.commandX,
              to: lastLine(block),
              toX: block.endX > 0 ? block.endX : undefined,
            }
          );
        },
        colours: () => findColours(this.terminal.element),
      },
      options.findRunner ? { runner: options.findRunner } : {},
    );
    // Clearing the screen takes the blocks it blanked. ED 2 blanks the shown
    // lines and xterm drops their markers after this handler, which would
    // leave a block begun in the scrollback ending nowhere: every block that
    // reaches the screen goes, and so does a command still running, whose
    // output so far ends at the cursor. ED 0 from the top-left corner, as
    // Node's console.clear() sends, blanks the same lines. ED 0 lower down
    // blanks the lines below the cursor, and the cursor's own line when it
    // stands at its start: a block reaching them goes, but a command still
    // running goes only with its command line, since a progress display
    // redraws its output that way. ED 3 drops the scrollback, whose blocks go
    // with their markers; ConPTY's `cls` first blanks each shown line with
    // EL, which keeps markers, so a shown block whose command line is blank
    // goes too. A full-screen program clears its own screen, not this one.
    this.terminal.parser.registerCsiHandler({ final: "J" }, (params) => {
      const screen = this.terminal.buffer.active;
      if (screen.type !== "normal" || !SHELL_KINDS.has(this.#spec.kind)) return false;
      const cursor = screen.baseY + screen.cursorY;
      const below = cursor + (screen.cursorX > 0 ? 1 : 0);
      const whole = params[0] === 2 || (params[0] === 0 && below === screen.baseY);
      const gone = whole
        ? (_first: number, last: number) => last >= screen.baseY
        : params[0] === 0
          ? (_first: number, last: number) => last >= below
          : params[0] === 3
            ? (first: number) => !screen.getLine(first)?.translateToString(true).trim()
            : undefined;
      // Past ED 2's and ED 0's whole screen, a running command is judged by its command line.
      const openEnd = whole ? cursor : -1;
      if (gone && this.#blocks.erased(gone, openEnd)) this.#notify();
      return false;
    });
    // A reset (RIS) replaces the buffers but keeps their markers where they
    // were: the blocks would frame what is written there next.
    this.terminal.parser.registerEscHandler({ final: "c" }, () => {
      this.#forgetBlocks();
      this.find.reset();
      return false;
    });
    // Blocks and completions are offered on the normal screen only.
    this.terminal.buffer.onBufferChange(() => {
      if (this.terminal.buffer.active.type === "normal" && !this.#checkpointWriting)
        this.#readLateMarks();
      if (this.terminal.buffer.active.type === "normal") this.#blocks.reflow("resize");
      this.#notify();
    });
    this.terminal.onScroll(() => {
      if (this.terminal.buffer.active.type === "normal") this.#blocks.reflow("scroll");
      this.#keepChoiceInView();
    });
    // The completion list's keys, until the app adds its own shortcuts.
    this.setKeyHandler(() => false);
    // Its place is a cell, which a resize moves.
    this.terminal.onResize(() => {
      // The rows they name moved while the screen they are on was hidden.
      if (this.#lateMarks && !this.#checkpointWriting) this.#lateMarks.placed = false;
      if (this.terminal.buffer.active.type === "normal") this.#blocks.reflow("resize");
      this.#closeCompletion();
      if (this.#suggestions) void this.#refreshGhost();
    });
    if (this.#suggestions) {
      this.terminal.onWriteParsed(() => void this.#refreshGhost());
      this.#stopSuggestions = this.#suggestions.subscribe(() => {
        this.#suggestCache = undefined;
        void this.#refreshGhost();
      });
    }
    // iTerm2 shell integration identifies itself separately from its OSC 133
    // prompt marks. Remember only a bounded shell name for this session.
    this.terminal.parser.registerOscHandler(1337, (data) => {
      if (!this.#checkpointWriting && data.startsWith("ShellIntegrationVersion="))
        this.#integratedShell = integratedShell(data);
      return false;
    });
    this.terminal.parser.registerOscHandler(7, (data) => {
      if (this.#config.shellIntegration && this.#parsingCurrentOutput()) {
        this.#folderReported(data);
        if (this.#directoryReportsAllowed)
          this.#taskPorts.prompt(this.#taskFolder(this.#nextDirectory));
      }
      return false;
    });
    this.terminal.parser.registerOscHandler(133, (data) => {
      if (this.#checkpointWriting) return false;
      this.#readLateMarks(false);
      // Counted whatever the settings, from the session's first byte, as the
      // backend counts them; output from an earlier session is not this one's.
      const segment = this.#parsingCurrentOutput() ? this.#outputCounter.handle(data) : undefined;
      // Shell integration off for this session: its marks mean nothing here.
      if (!this.#config.shellIntegration) return false;
      if (this.#parsingCurrentOutput()) {
        if (/^C(?:;|$)/u.test(data) && options.taskPortChecker && this.spec.kind === "local") {
          const screen = this.terminal.buffer.active;
          const folder =
            screen.type === "normal" && screen.cursorX === 0
              ? this.#taskFolder(this.#promptDirectory)
              : undefined;
          this.#taskPorts.start(folder, folder ? options.taskPortChecker(folder) : undefined, mark);
        } else if (/^D(?:;|$)/u.test(data)) {
          this.#taskPorts.end(data, this.terminal.buffer.active);
        }
        if (this.#shellMarked(data, segment))
          this.#taskPorts.prompt(this.#taskFolder(this.#promptDirectory));
        if (SHELL_KINDS.has(this.#spec.kind)) this.#notify();
      }
      this.#recorder?.shellMark(data, segment);
      // A new prompt waits for input; a command that ended with a
      // non-zero status failed.
      if (data === "A" || data.startsWith("A;")) this.#mark("waiting");
      if (data === "D" || /^D;-?\d+(?:;|$)/u.test(data)) options.onCommandEnded?.();
      const ended = /^D;(-?\d+)/u.exec(data);
      if (ended && Number(ended[1]) !== 0) this.#mark("error");
      return false;
    });
    this.terminal.onBell(() => {
      const { bell } = this.#config;
      if (bell === "off" || this.#checkpointWriting) return;
      this.#mark("waiting");
      if (bell === "sound") this.#ring?.();
    });
    this.terminal.onSelectionChange(() => {
      if (!this.#config.copyOnSelect) return;
      const text = this.terminal.getSelection();
      if (text !== "") this.#copy?.(text);
    });
    this.terminal.parser.registerOscHandler(52, (data) => {
      this.#handleOsc52(data);
      return true;
    });
    let userInput = false;
    const tracksUserInput = observeUserInput(this.terminal, () => {
      userInput = true;
    });
    this.terminal.onData((raw) => {
      // The program asked its question before the checkpoint: whatever the
      // terminal answers while it paints one is not an answer to anything.
      if (this.#checkpointWriting && !userInput) return;
      if (this.#answered && tracksUserInput && !userInput && !isFocusReport(raw)) return;
      // Asked for by the program that was lost, not by the one that starts.
      if (this.#afterLoss && isFocusReport(raw)) return;
      this.#lastInteractionAt = Date.now();
      const fromUser = userInput;
      userInput = false;
      // A key for the shell ends the choice a jump made.
      if (fromUser && this.#chosen !== undefined) this.#choose(undefined);
      if (this.inputLocked) {
        // An opening PTY can issue a device query before open resolves. Only
        // the emulator's own replies belong to this pending session.
        if (
          this.#opening &&
          tracksUserInput &&
          !fromUser &&
          !this.#screenLocked &&
          this.#outputEpochs[0]?.epoch === this.#openEpoch
        )
          this.#input.push({ kind: "text", data: raw });
        return;
      }
      if ((this.#adding || this.#unshown) && fromUser) {
        if (raw !== "\u0003") {
          // What they do depends on the screen, which is whole in a moment.
          const [phone, pointer] = [this.#phoneInput, this.#fromPointer];
          const heard = this.#onLater?.();
          this.#typedMeanwhile.push({ type: () => this.#typeAgain(raw, phone, pointer, heard) });
          return;
        }
        // Ctrl+C goes ahead of what waits, as before a paste question.
        this.#dropWaiting();
      }
      // While files come, keys would go into the protocol; the backend
      // refuses them too. Ctrl+C stops the transfer.
      if (this.#transferring()) {
        if (raw.includes("\u0003")) this.cancelZmodem();
        return;
      }
      if (fromUser && this.#mac && this.rendererKind === "dom") this.#output.yieldForInput();
      const data = defusePaste(raw);
      if (!this.#accepting || data === "\u0003") {
        this.#clearGhost();
        this.#closeCompletion();
        this.#noteTyping(data);
        this.#checkFill();
      }
      // Wheel scrolling and Alt+click send arrow keys worked out from this
      // pane's screen; they mean nothing in another. Pastes that require
      // confirmation, and any input typed behind them while pending, hold
      // broadcast delivery until confirmed or dropped so peers stay in order.
      const broadcast = !this.#fromPointer && !this.#phoneInput;
      const holdBroadcast =
        broadcast &&
        data !== "\u0003" &&
        (this.#pasteQueue.length > 0 || (this.#config.paste === "ask" && isMultiLinePaste(data)));
      if (broadcast && !holdBroadcast) this.#onInput?.(data);
      if (data === "\u0003") this.interrupt();
      else
        this.#typeInput(data, {
          checkPaste: true,
          broadcast: holdBroadcast,
          accepted: this.#phoneInput?.accepted,
        });
    });
    this.terminal.onBinary((data) => {
      if (!this.inputLocked && !this.#checkpointWriting) {
        this.#used = true;
        const send = () => this.#input.push({ kind: "bytes", data: binaryStringToBytes(data) });
        if (this.#accepting) this.#accepting.follow.push(send);
        else send();
      }
    });
  }

  /** The cell a mark names: the cursor's, or where the mark read again was made. */
  #markCell(): { row: number; col: number } | undefined {
    if (!this.#replayed)
      return { row: this.#cursorRow(), col: this.terminal.buffer.active.cursorX };
    const { at } = this.#replayed;
    return at ? { row: this.terminal.buffer.active.baseY + at[0], col: at[1] } : undefined;
  }

  #cursorRow(): number {
    const buffer = this.terminal.buffer.active;
    return buffer.baseY + buffer.cursorY;
  }

  /** The folder of a prompt on this computer, as task ports are checked in. */
  #taskFolder(dir: DirectoryReport | undefined): string | undefined {
    return dir &&
      (dir.authority === "" ||
        dir.authority === "localhost" ||
        dir.authority === this.#initialDirectoryHost)
      ? dir.path
      : undefined;
  }

  /** The shell reported its folder (OSC 7). */
  #folderReported(data: string): void {
    this.#nextDirectory = this.#directoryReportsAllowed ? directoryReport(data) : undefined;
    this.#promptDirectory = undefined;
  }

  /**
   * One OSC 133 mark of this session: where its prompts, folders and command
   * blocks are. `true` when it placed a prompt. Says nothing to anyone, so
   * marks from before a checkpoint are read again through it too.
   */
  #shellMarked(data: string, segment: MarkSegment | undefined): boolean {
    const previous = this.#marks.promptMarker;
    this.#marks.handle(data);
    let prompted = false;
    if (/^[CD](?:;|$)/u.test(data)) {
      this.#directoryReportsAllowed = data.startsWith("D");
      this.#nextDirectory = undefined;
      this.#promptDirectory = undefined;
    } else if (/^A(?:;|$)/u.test(data)) {
      this.#directoryReportsAllowed = true;
    } else if (this.#marks.promptMarker && this.#marks.promptMarker !== previous) {
      prompted = true;
      this.#directoryReportsAllowed = false;
      this.#promptDirectory = this.#nextDirectory;
      if (this.#nextDirectory) this.#shellFolder = this.#nextDirectory;
      // The login shell may report its machine name even for a local pane
      // or an SSH alias. Learn that spelling only from the first marked prompt
      // before user input, never from a later shell or a nested SSH command.
      if (
        this.#firstDirectoryPrompt &&
        (this.spec.kind === "local" || this.spec.kind === "host") &&
        this.#typingRevision === this.#directoryStartInput
      )
        this.#initialDirectoryHost = this.#nextDirectory?.authority;
      this.#firstDirectoryPrompt = false;
      this.#nextDirectory = undefined;
    }
    if (SHELL_KINDS.has(this.#spec.kind)) {
      const outputKey =
        segment?.kind === "begin" ? `${this.#openEpoch}:${segment.ordinal}` : undefined;
      this.#blocks.handle(data, this.#promptDirectory?.path, outputKey);
    }
    return prompted;
  }

  /**
   * Reads the marks from before the checkpoint again, now that the shell's
   * screen is shown. `placed` false: their cells are not known any more, only
   * what they say. Reaches the blocks, the prompt and the folder, never a
   * notification or a rule. O(marks).
   */
  #readLateMarks(placed = true): void {
    const late = this.#lateMarks;
    if (!late) return;
    this.#lateMarks = undefined;
    const { shell } = late;
    let input: { marker: IMarker | undefined; x: number } | undefined;
    try {
      for (const { data, folder, at, ageMs } of shell.marks) {
        this.#replayed = { at: placed && late.placed ? at : null, ageMs };
        const segment = this.#outputCounter.handle(data);
        if (!this.#config.shellIntegration) continue;
        if (folder !== null) this.#folderReported(folder);
        this.#shellMarked(data, segment);
      }
      if (!this.#config.shellIntegration) return;
      if (shell.folder !== null) this.#folderReported(shell.folder);
      const start = this.#marks.input;
      if (start) {
        const { active } = this.terminal.buffer;
        const marker = this.terminal.registerMarker(start.line - active.baseY - active.cursorY);
        input = { marker, x: start.x };
      }
    } finally {
      this.#replayed = undefined;
    }
    if (shell.prompted) this.#recorder?.resume(input);
  }

  /** What happened here while it was off screen. For `useSyncExternalStore`. */
  getActivity = (): PaneAttention => this.#activity;

  /** Whether the pane is on screen in this window. */
  get watched(): boolean {
    return this.#watched;
  }

  /** When output or input last passed through this pane, for agent sleep (spec 10-R10). */
  get lastInteractionAt(): number {
    return this.#lastInteractionAt;
  }

  /** Agent sleep stopped this pane's agent; opening the pane resumes it (spec 10-R10). */
  get sleeping(): boolean {
    return this.#sleeping;
  }

  /**
   * Stops a running plain agent that has a conversation to resume, and keeps
   * the pane as an exited agent so Resume conversation starts that
   * conversation again (spec 10-R10). Returns whether the agent stopped. A
   * close that fails leaves the agent running and the pane awake.
   */
  async sleep(): Promise<boolean> {
    const spec = this.#spec;
    const session = this.#session;
    if (
      this.#disposed ||
      this.#sleeping ||
      spec.kind !== "plain-agent" ||
      spec.conversation === undefined ||
      session === undefined ||
      this.#status.kind !== "running"
    )
      return false;
    this.#sleeping = true;
    try {
      await session.close();
    } catch (error) {
      if (!isEndedSession(error)) {
        // Wait a whole interval again rather than retry at once.
        this.#lastInteractionAt = Date.now();
        this.#sleeping = false;
        this.#notify();
        return false;
      }
    }
    if (this.#disposed) return false;
    // The exit report may arrive later than the close, or not at all.
    if (this.#session === session) {
      this.#session = undefined;
      this.#setStatus({ kind: "exited", code: null });
    }
    if (this.#spec.kind === "plain-agent" && !this.#spec.exited) {
      this.#setSpec({ ...this.#spec, exited: true });
      this.#specChanged?.();
    }
    this.#notify();
    return true;
  }

  /** On screen or not: coming on screen marks everything seen. */
  setWatched(watched: boolean): void {
    if (this.#watched === watched) return;
    this.#watched = watched;
    if (!watched) this.#clearGhost();
    if (watched) this.#activity = "idle";
    this.#notify();
  }

  /** A status report from the agent can arrive independently of terminal output. */
  markAgentActivity(activity: Exclude<PaneAttention, "idle">): void {
    this.#mark(activity);
  }

  /** Raises the activity while off screen; O(1) per call, notifies on change only. */
  #mark(activity: PaneAttention): void {
    if (this.#watched || ACTIVITY_RANK[activity] <= ACTIVITY_RANK[this.#activity]) return;
    this.#activity = activity;
    this.#notify();
  }

  /** The saved host whose link the bar of a waiting terminal is about. */
  get #waitingHost(): string | undefined {
    if (this.#savedLinkHost !== undefined) return this.#savedLinkHost;
    // An agent's tab follows the link only while its session waits for it.
    if (this.#awaySince === undefined || this.#spec.kind !== "plain-agent") return undefined;
    return this.#spec.hostId ?? undefined;
  }

  #watchLink(): void {
    const host = this.#waitingHost;
    if (!host || this.#stopLink || !this.#hostLinks) return;
    this.#stopLink = this.#hostLinks.subscribe(
      host,
      (link) => {
        this.#link = link;
        this.#linkError = undefined;
        this.#refreshCached();
      },
      (error) => this.#linkFailed(error),
    );
  }

  #linkFailed(error: unknown): void {
    this.#linkError = errorMessage(error);
    this.#refreshCached();
  }

  #refreshCached(): void {
    const status = this.#status;
    if (this.#disposed || (status.kind !== "cached" && status.kind !== "away")) return;
    this.#setStatus({ ...status, link: this.#link, error: this.#linkError });
  }

  /** Whether the bar about the supervised host shows. */
  get #waitsForHost(): boolean {
    return this.#status.kind === "cached" || this.#status.kind === "away";
  }

  /** Reconnects the supervised host now. */
  reconnectNow(): void {
    const host = this.#waitingHost;
    if (!this.#waitsForHost || !host || !this.#hostLinks) return;
    void this.#hostLinks
      .reconnect(host, (prompt, withdrawn) => this.#ask(prompt, withdrawn))
      .catch((error: unknown) => this.#linkFailed(error));
  }

  /** Its program goes on when the app ends, and the next start finds it. */
  get outlivesApp(): boolean {
    return this.#answered && (this.#status.kind === "running" || this.#status.kind === "away");
  }

  /** What this terminal opens: the spec it was made with, or the key of the session it made. */
  get spec(): SessionSpec {
    return this.#spec;
  }

  /** For `useSyncExternalStore`: changes when {@link spec} does, as when an attach names its session. */
  subscribeSpec = (listener: Listener): (() => void) => {
    this.#specListeners.add(listener);
    return () => {
      this.#specListeners.delete(listener);
    };
  };

  get lostConversation(): ConversationSpec | undefined {
    const spec = this.#spec;
    const status = this.#status;
    if (
      spec.kind === "unavailable" &&
      spec.saved.kind === "unavailable" &&
      status.kind === "failed"
    ) {
      const { reason, conversation } = spec.saved;
      if (
        reason === "plainAgentExited" ||
        (reason === "plainAgent" && conversation?.hostId === null)
      )
        return conversation ?? undefined;
    }
    return spec.kind === "plain-agent" &&
      spec.exited &&
      status.kind === "exited" &&
      spec.conversation?.hostId === spec.hostId
      ? spec.conversation
      : undefined;
  }

  get keepAfterExit(): boolean {
    // The PTY may exit before the open reply supplies its conversation.
    return (
      this.#spec.kind === "plain-agent" && (this.#opening || this.#spec.conversation !== undefined)
    );
  }

  /** The CLI supplied a recognized prompt, turn or result. */
  agentReady = false;
  agentResponded = false;
  #awaitingAgentResponse = false;

  get outputSettled(): boolean {
    return this.#sessionWritten === this.#sessionParsed;
  }

  rememberConversation(conversation: ConversationSpec): void {
    const spec = this.#spec;
    if (spec.kind !== "plain-agent") return;
    if (
      spec.hostId !== conversation.hostId ||
      (spec.conversation?.cli === conversation.cli && spec.conversation.id === conversation.id)
    )
      return;
    this.#setSpec({ ...spec, conversation });
    this.#specChanged?.();
  }

  /** Replaces what this terminal opens, and tells the views that show it. */
  #setSpec(spec: SessionSpec): void {
    this.#spec = spec;
    for (const listener of this.#specListeners) listener();
  }

  /** Waits for the open reply, or yields so the pane can show its SSH prompt. */
  waitForOpenOrPrompt(): Promise<void> {
    const opening = this.#inflight;
    if (!opening || this.getPrompt()) return Promise.resolve();
    return new Promise((resolve) => {
      const finish = () => {
        stop();
        resolve();
      };
      const stop = this.subscribe(() => {
        if (this.getPrompt()) finish();
      });
      void opening.then(finish, finish);
    });
  }

  /**
   * Holds the first open of this terminal until `until` settles. Called
   * right after it was made, by the pane that takes the place of one whose
   * session must close first.
   */
  holdOpenUntil(until: Promise<unknown>): void {
    this.#openGate = until.catch(() => undefined);
    this.#heldUntil = this.#openGate;
  }

  /** Cancels the supervised host's current reconnect. */
  stopReconnecting(): void {
    const host = this.#waitingHost;
    if (!this.#waitsForHost || !host || !this.#hostLinks) return;
    void this.#hostLinks.cancel(host).catch((error: unknown) => this.#linkFailed(error));
  }

  /** Whether the pane can accept user input now. */
  get inputLocked(): boolean {
    return (
      this.#finalOutput !== undefined ||
      this.#screenLocked ||
      (this.#status.kind !== "running" && sessionHost(this.#spec) !== undefined)
    );
  }

  get #screenLocked(): boolean {
    return (
      (this.#screenGap && !this.#adding && !this.#unshown) ||
      this.#desktopControl?.local === false ||
      // What is typed for a new shell on this computer waits for it.
      (this.#afterLoss && this.#spec.kind !== "local") ||
      this.#waitsForHost
    );
  }

  /**
   * Hears what the user types here, for broadcast input. `later` is asked for a
   * key that waits, and hears it once it is typed.
   */
  setInputListener(
    listener: ((data: string) => void) | undefined,
    accept?: AcceptListener,
    later?: () => (data: string) => void,
  ): void {
    this.#onAccept = accept;
    this.#onLater = later;
    this.#onInput = listener;
  }

  #inputEpoch = 0;

  /**
   * Counts the changes to what this pane's automatic input was decided on:
   * a broadcast it left or joined, a sign-in prompt. A native write carries
   * the count it was decided at, and the backend refuses it once told of a
   * newer one.
   */
  get inputEpoch(): number {
    return this.#inputEpoch;
  }

  /** Bytes of this session's output the terminal has parsed. */
  get outputSeen(): number {
    return this.#parsedBytes;
  }

  /** Raises {@link inputEpoch} and tells the backend. O(1). */
  invalidateInput(): void | Promise<void> {
    this.#inputEpoch += 1;
    const acknowledgement = this.#session?.inputChanged?.(this.#inputEpoch);
    // Prompt changes also invalidate input without awaiting a UI transition.
    acknowledgement?.catch((error: unknown) =>
      console.warn("Could not report an input change", error),
    );
    return acknowledgement;
  }

  /** Why a context paste cannot safely be inserted into this agent. */
  agentPasteProblem(savedNotes: boolean): string | undefined {
    if (this.terminal.modes.bracketedPasteMode) return undefined;
    return (
      "Could not verify bracketed paste. " +
      (savedNotes ? "Your notes are saved. " : "") +
      "Enable bracketed paste in this agent while the tab is open, or choose another agent."
    );
  }

  /** Whether the shell is asking for a password or another secret now. */
  get atSecretPrompt(): boolean {
    return atSecretPrompt(this.terminal.buffer.active);
  }

  /** Whether the line a line feed just left asked for a secret: read it from `terminal.onLineFeed`. */
  get leftSecretPrompt(): boolean {
    return leftSecretPrompt(this.terminal.buffer.active);
  }

  /**
   * Types text a trigger sends, as `type` does (into the history, not
   * broadcast), unless the shell is asking for a
   * secret or a full-screen program has the screen: there, keys would be a
   * password or an editor's commands. `false` when it was not sent.
   */
  sendFromTrigger(data: string): boolean {
    if (!this.canSendFromTrigger) return false;
    this.type(data);
    return true;
  }

  /**
   * Whether a command may go on the line: as for a trigger, and, where the
   * shell marks its prompts, at one.
   */
  get canInsertCommand(): boolean {
    return this.canSendFromTrigger && this.#marks.atPrompt !== false;
  }

  /**
   * Opens the completion list for the word being typed, from the command
   * specs: only where the shell marks its prompt (OSC 133) and waits at
   * it, on the normal screen, not at a password prompt, with the cursor at
   * the end of the line. `false` when there is nothing to offer.
   */
  async complete(): Promise<boolean> {
    this.#closeCompletion();
    const request = this.#completionRequest;
    this.#clearGhost();
    const prompt = this.#marks.promptMarker;
    const dir = this.#promptDirectory;
    const paths = this.#paths;
    const scope = paths?.current();
    const session = this.#session;
    let lookup = this.#readingDirectory;
    const edit = lookup?.current() ? lookup.edit : undefined;
    const erased = edit?.erased ?? 0;
    const read = () => this.#completionLine(erased);
    if (lookup && edit) {
      // A shortcut may arrive with the cursor inside an unfinished erase or folder name.
      // Wait for the accepted input before deciding which directory this shortcut needs.
      const active = lookup;
      await active.result.catch(() => {});
      if (request !== this.#completionRequest || !active.current()) return false;
      this.#readingDirectory = active;
      try {
        if (
          !(await this.#waitForPathEcho(
            edit,
            () => request === this.#completionRequest && active.current(),
          ))
        )
          return false;
      } finally {
        if (this.#readingDirectory === active) this.#readingDirectory = undefined;
      }
      if (request !== this.#completionRequest || !active.current()) return false;
    }
    const match = await stableSuggestions(read, COMMANDS, loadSpec);
    if (!match || request !== this.#completionRequest) return false;
    let { line, typed, items } = match;
    if (
      edit &&
      line.slice(0, line.length - typed.current.length) !==
        edit.before.slice(0, edit.before.length - tokenize(edit.before).current.length)
    )
      return false;
    let validPath: (() => boolean) | undefined;
    if (
      dir &&
      paths &&
      scope &&
      session &&
      prompt &&
      !this.inputLocked &&
      this.#status.kind === "running" &&
      this.#config.shellIntegration &&
      matchesAuthority(dir, scope, this.#initialDirectoryHost) &&
      this.#marks.promptMarker === prompt &&
      items.length < MAX_SUGGESTIONS
    ) {
      let query = pathQuery(line, typed, dir.path, scope.root);
      if (query) {
        const current = () => {
          const now = paths.current();
          return (
            !this.#disposed &&
            !this.inputLocked &&
            this.#config.shellIntegration &&
            this.#session === session &&
            this.#promptDirectory === dir &&
            this.#marks.promptMarker === prompt &&
            now?.project === scope.project &&
            now.root === scope.root &&
            now.host === scope.host
          );
        };
        const keyFor = (folder: string) =>
          JSON.stringify([this.#openEpoch, scope.project, scope.root, scope.host, folder]);
        const listDirectory = (folder: string) => {
          const reading = {
            directory: dir,
            key: keyFor(folder),
            current,
            result: paths.list(scope.project, folder).finally(() => {
              if (this.#readingDirectory === reading) this.#readingDirectory = undefined;
            }),
          };
          this.#readingDirectory = reading;
          return reading;
        };
        try {
          if (lookup && (lookup.key !== keyFor(query.folder) || lookup.directory !== dir)) {
            await lookup.result.catch(() => {});
            lookup = undefined;
          }
          if (request !== this.#completionRequest || !current() || read() === undefined)
            return false;
          lookup ??= listDirectory(query.folder);
          const result = await lookup.result.catch(() => undefined);
          if (request !== this.#completionRequest || !current()) return false;
          if (read() !== line) {
            // Only the current argument may have changed while the directory was loading.
            const echoed = await stableSuggestions(read, COMMANDS, loadSpec);
            if (
              !echoed ||
              request !== this.#completionRequest ||
              !current() ||
              echoed.line.slice(0, echoed.line.length - echoed.typed.current.length) !==
                line.slice(0, line.length - typed.current.length)
            )
              return false;
            const next = pathQuery(echoed.line, echoed.typed, dir.path, scope.root);
            if (!next || next.folder !== query.folder) return false;
            query = next;
            ({ line, typed, items } = echoed);
          }
          if (result) {
            const names = new Set(items.map((item) => item.name));
            items.push(
              ...pathSuggestions(query, result.entries, MAX_SUGGESTIONS - items.length).filter(
                (item) => !names.has(item.name),
              ),
            );
            validPath = current;
          }
        } catch {
          // A closed SFTP link, revoked scope or oversized listing leaves the static entries usable.
        }
      }
    }
    if (request !== this.#completionRequest) return false;
    if (
      this.#disposed ||
      this.#marks.promptMarker !== prompt ||
      read() !== line ||
      items.length === 0
    ) {
      this.#closeCompletion();
      return false;
    }
    const buffer = this.terminal.buffer.active;
    this.#clearGhost();
    this.#completionPrompt = prompt;
    this.#completionErased = erased;
    this.#pathStillCurrent = validPath;
    this.#completion = {
      items,
      line,
      selected: 0,
      current: typed.current,
      column: buffer.cursorX,
      row: buffer.cursorY,
    };
    this.#notify();
    return true;
  }

  #clearGhost(): void {
    this.#suggestRevision++;
    this.#ghost?.dispose();
    this.#ghost = undefined;
  }
  #ghostHost(): string | undefined {
    if (
      this.#disposed ||
      this.#status.kind !== "running" ||
      this.inputLocked ||
      this.#transferring() ||
      !this.#config.historySuggestions ||
      this.#completion ||
      !this.#watched ||
      this.#pasteQueue.length
    )
      return undefined;
    return this.#suggestions?.current(this.#integratedShell);
  }
  async #refreshGhost(): Promise<void> {
    this.#clearGhost();
    const host = this.#ghostHost();
    const prompt = this.#marks.promptMarker;
    const line = this.#typedLine();
    if (host === undefined || !prompt || !line || !this.#suggestions) {
      if (host === undefined || !prompt) this.#suggestCache = undefined;
      return;
    }
    const revision = this.#suggestRevision;
    if (this.#suggestCache?.host !== host || this.#suggestCache.prompt !== prompt) {
      this.#suggestCache = { host, prompt, data: this.#suggestions.read() };
    }
    try {
      const { history, snippets } = await this.#suggestCache.data;
      if (
        revision !== this.#suggestRevision ||
        this.#ghostHost() !== host ||
        this.#marks.promptMarker !== prompt ||
        this.#typedLine() !== line
      )
        return;
      const rest = historySuffix(line, history, snippets);
      const column = this.terminal.buffer.active.cursorX;
      if (!rest || column >= this.terminal.cols) return;
      const mark = this.terminal.registerMarker(0);
      if (!mark) return;
      const decoration = this.terminal.registerDecoration({
        marker: mark,
        x: column,
        width: this.terminal.cols - column,
        layer: "top",
      });
      if (!decoration) {
        mark.dispose();
        return;
      }
      decoration.onRender((element) => {
        element.textContent = rest;
        element.classList.add("terminal-history-suggestion");
        element.setAttribute("aria-hidden", "true");
      });
      this.#ghost = {
        host,
        prompt,
        line,
        rest,
        dispose: () => {
          decoration.dispose();
          mark.dispose();
        },
      };
    } catch {
      /* A locked or unreadable history offers no fallback. */
    }
  }
  #ghostKey(event: KeyboardEvent): boolean {
    const ghost = this.#ghost;
    if (!ghost || this.#accepting) return false;
    const plain = !event.altKey && !event.ctrlKey && !event.metaKey && !event.shiftKey;
    const word =
      event.key === "ArrowRight" &&
      !event.metaKey &&
      !event.shiftKey &&
      (this.#mac ? event.altKey && !event.ctrlKey : event.ctrlKey && !event.altKey);
    if (!word && !(plain && (event.key === "ArrowRight" || event.key === "End"))) return false;
    if (
      this.#ghostHost() !== ghost.host ||
      this.#marks.promptMarker !== ghost.prompt ||
      this.#typedLine() !== ghost.line
    )
      return false;
    const text = word ? suggestionWord(ghost.rest) : ghost.rest;
    // Valid while the host, prompt and typed line it was accepted for stand.
    // Output redraws the suggestion as a new object (a cursor shown or
    // hidden does), which changes none of them.
    this.#acceptText(
      text,
      () =>
        this.#suggestions?.current(this.#integratedShell) === ghost.host &&
        this.#marks.promptMarker === ghost.prompt &&
        this.#typedLine() === ghost.line,
      () => this.#clearGhost(),
    );
    event.preventDefault();
    return true;
  }
  /**
   * Later broadcast keys retain their original targets and wait for this
   * suffix: they go to peers when this pane sent them after it.
   */
  get pendingCompletion(): Promise<boolean> | undefined {
    return this.#accepting?.released;
  }

  #acceptText(text: string, valid: () => boolean, close: () => void): void {
    if (this.#status.kind !== "running" || this.inputLocked || this.atSecretPrompt) return;
    const deliver = () => this.type(text);
    if (this.#accepting) return;
    if (this.#onAccept) {
      // Reserve before the source probe. Both the prompt mark and the editable
      // line remain observable until the suffix reaches the original writer.
      const pending: PendingCompletion = { follow: [] };
      this.#accepting = pending;
      let settle!: (sent: boolean) => void;
      const validated = new Promise<boolean>((resolve) => {
        settle = resolve;
      });
      let release!: (sent: boolean) => void;
      pending.released = new Promise<boolean>((resolve) => {
        release = resolve;
      });
      const session = this.#session;
      const prompt = this.#marks.promptMarker;
      const probe = this.#onAccept(
        text,
        () => this.#accepting === pending && valid(),
        deliver,
        validated,
      );
      if (!probe) {
        this.#accepting = undefined;
        settle(false);
        release(false);
        return;
      }
      pending.result = probe.then(
        (sent) => sent && this.#accepting === pending && this.#marks.promptMarker === prompt,
        () => false,
      );
      void pending.result.then((sent) => {
        settle(sent);
        if (this.#accepting !== pending) {
          release(false);
          return;
        }
        this.#accepting = undefined;
        if (sent || pending.follow.length) close();
        // A refused suffix is dropped; keys typed after it still belong to
        // this prompt when the stream and the prompt are the same.
        const keep =
          sent ||
          (!this.#disposed && this.#session === session && this.#marks.promptMarker === prompt);
        release(keep);
        if (keep) for (const send of pending.follow) send();
      });
    } else if (valid()) {
      this.#onInput?.(text);
      deliver();
      close();
    }
  }

  /** The completion list showing, if any. For `useSyncExternalStore`. */
  getCompletion = (): CompletionState | undefined => this.#completion;

  /** Types the rest of suggestion `index`, and a space, without Enter. */
  acceptCompletion(index?: number): void {
    if (this.inputLocked) return;
    const open = this.#completion;
    const item = open?.items[index ?? open.selected];
    if (!open || !item || !item.name.startsWith(open.current)) return;
    // The host may have redrawn the line, or asked something else, since.
    const pathCurrent =
      item.kind === "file" || item.kind === "directory" ? this.#pathStillCurrent : undefined;
    if (
      this.#marks.promptMarker !== this.#completionPrompt ||
      this.#completionLine() !== open.line ||
      (pathCurrent && !pathCurrent())
    ) {
      this.#closeCompletion();
      return;
    }
    const rest = item.name.slice(open.current.length) + (item.kind === "directory" ? "" : " ");
    // oxlint-disable-next-line no-control-regex -- control characters are what it refuses
    if (/[\u0000-\u001f\u007f-\u009f]/u.test(rest)) return;
    // As if typed: panes typing together get it too, as they got the rest
    // of the word.
    const prompt = this.#marks.promptMarker;
    const erased = this.#completionErased;
    // As for a suggestion: the prompt and the line, whatever closed the list.
    this.#acceptText(
      rest,
      () =>
        this.#marks.promptMarker === prompt &&
        this.#completionLine(erased) === open.line &&
        (!pathCurrent || pathCurrent()),
      () => this.#closeCompletion(),
    );
  }

  /** A cell's size on screen, in CSS pixels, to place the list at the cursor. */
  cellSize(): { width: number; height: number } {
    const screen = this.terminal.element?.querySelector(".xterm-screen");
    const width = screen ? screen.clientWidth / this.terminal.cols : 0;
    const height = screen ? screen.clientHeight / this.terminal.rows : 0;
    return { width, height };
  }

  /**
   * Keys on their way to the shell: a line sent leaves the
   * prompt until the shell marks another, for a shell that sends no C mark.
   */
  #sent(data: string): void {
    const listing = this.#readingDirectory;
    if (data && listing?.current()) {
      this.#closeCompletion();
      const line = this.#completionLine(listing.edit?.erased ?? 0);
      // A split erase can temporarily leave a cell after the cursor. Continue an existing
      // observation there, but never start one on an unreadable or hidden prompt.
      if (
        this.atSecretPrompt ||
        this.terminal.buffer.active.type === "alternate" ||
        !this.#marks.input
      ) {
        if (listing.edit) listing.edit.invalid = true;
      } else if (line !== undefined || listing.edit) {
        let edit = listing.edit;
        if (!edit && line !== undefined) {
          edit = {
            before: line,
            kept: line.length,
            key: pathEchoKey(),
            ready: Promise.resolve(true),
            prefixes: new Uint8Array(0),
            addedCells: [],
            erased: 0,
            changed: false,
            longestEcho: line.length,
            endingErase: false,
            queued: 0,
            invalid: false,
          };
          listing.edit = edit;
        }
        if (edit && !edit.invalid) {
          delete edit.clearedAt;
          if (line !== undefined && line !== edit.before) edit.changed = true;
          if (data === "\u007f" || data === "\b") {
            let width = edit.addedCells.pop();
            if (width === undefined) {
              const kept = edit.before.slice(0, edit.kept);
              const last = Array.from(kept).at(-1);
              width = last ? (last.charCodeAt(0) < 128 ? 1 : 2) : 0;
              if (last && line === kept) {
                const screen = this.terminal.buffer.active;
                const preceding = screen
                  .getLine(screen.baseY + screen.cursorY)
                  ?.getCell(screen.cursorX - 1);
                // The trailing cell of a double-width glyph has width zero.
                if (preceding) width = preceding.getWidth() || 2;
              }
              edit.kept -= last?.length ?? 0;
            }
            edit.erased += width;
            edit.endingErase = true;
          } else if (
            edit.addedCells.length + data.length <= MAX_PATH_EDIT &&
            /^[\p{L}\p{N}_./:+@,%= -]+$/u.test(data)
          ) {
            appendPathEdit(edit, data);
            edit.endingErase = false;
          } else edit.invalid = true;
        }
      }
    }
    if (/[\r\n]/u.test(data)) {
      this.#marks.submitted();
    }
  }

  #closeCompletion(): void {
    this.#completionRequest++;
    this.#checkPathEcho?.();
    this.#pathStillCurrent = undefined;
    this.#completionErased = 0;
    if (!this.#completion) return;
    this.#completion = undefined;
    this.#notify();
  }

  #waitForPathEcho(edit: PathEdit, current: () => boolean): Promise<boolean> {
    return new Promise((resolve) => {
      const finish = (ready: boolean) => {
        clearTimeout(timer);
        this.#checkPathEcho = undefined;
        resolve(ready);
      };
      let comparing: string | undefined;
      const live = () =>
        current() &&
        !edit.invalid &&
        !this.atSecretPrompt &&
        this.terminal.buffer.active.type !== "alternate";
      const check = (atDeadline = false) => {
        if (!live()) return finish(false);
        const line = this.#completionLine(edit.erased);
        if (line === undefined) {
          if (atDeadline) finish(false);
          return;
        }
        edit.longestEcho = Math.max(edit.longestEcho, line.length);
        if (line !== edit.before) edit.changed = true;
        // A fragmented append can briefly equal the final, shortened argument before
        // any erase reaches the terminal. Wait for the erase during streaming. At the
        // deadline zsh may have painted only the final edit, so verify the line itself.
        if (!atDeadline && edit.endingErase && edit.longestEcho <= line.length) {
          const screen = this.terminal.buffer.active;
          const tail = screen
            .getLine(screen.baseY + screen.cursorY)
            ?.translateToString(true, screen.cursorX);
          const cleared = edit.clearedAt;
          const erasedToEnd =
            cleared?.row === screen.baseY + screen.cursorY && cleared.column === screen.cursorX;
          if (!erasedToEnd && (!tail || /[^ ]/u.test(tail))) return;
          edit.changed = true;
        }
        if (
          (!edit.changed && !atDeadline) ||
          line.length < edit.kept + edit.addedCells.length ||
          !line.startsWith(edit.before.slice(0, edit.kept))
        ) {
          if (atDeadline) finish(false);
          return;
        }
        if (!edit.addedCells.length) {
          const matches = line.length === edit.kept;
          if (matches || atDeadline) finish(matches);
          return;
        }
        if (line === comparing && !atDeadline) return;
        comparing = line;
        void matchesPathSuffix(edit, line.slice(edit.kept)).then(
          (matches) => {
            if (this.#checkPathEcho !== check) return;
            const ready = matches && live() && this.#completionLine(edit.erased) === line;
            if (ready || atDeadline) finish(ready);
          },
          () => {
            if (this.#checkPathEcho === check) finish(false);
          },
        );
      };
      // Missing echo leaves no safe suffix to offer. Release the observation even on a silent link.
      const timer = setTimeout(() => check(true), 3000);
      this.#checkPathEcho = check;
      check();
    });
  }

  /** The keys the list takes while it shows; `true` when one was taken. */
  #completionKey(event: KeyboardEvent): boolean {
    const open = this.#completion;
    if (!open || this.#accepting) return false;
    if (["Shift", "Control", "Alt", "Meta"].includes(event.key)) return false;
    const plain = !event.ctrlKey && !event.altKey && !event.metaKey && !event.shiftKey;
    if (plain && (event.key === "ArrowDown" || event.key === "ArrowUp")) {
      const step = event.key === "ArrowDown" ? 1 : -1;
      const count = open.items.length;
      this.#completion = { ...open, selected: (open.selected + step + count) % count };
      this.#notify();
      event.preventDefault();
      return true;
    }
    if (plain && (event.key === "Enter" || event.key === "Tab")) {
      // The line moved on since the list opened: the key is the shell's.
      if (
        this.#marks.promptMarker !== this.#completionPrompt ||
        this.#completionLine() !== open.line
      ) {
        this.#closeCompletion();
        return false;
      }
      event.preventDefault();
      this.acceptCompletion();
      return true;
    }
    if (plain && event.key === "Escape") {
      event.preventDefault();
      this.#closeCompletion();
      return true;
    }
    // Anything else closes the list and goes to the shell as it would.
    this.#closeCompletion();
    return false;
  }

  /**
   * The command line typed so far, from where the shell said input starts
   * to the cursor, when the cursor ends it; `undefined` when completing
   * would guess.
   */
  #typedLine(marks = this.#marks, erased = 0): string | undefined {
    const screen = this.terminal.buffer.active;
    const input = marks.input;
    if (screen.type === "alternate" || !input || this.atSecretPrompt) return undefined;
    const row = screen.baseY + screen.cursorY;
    if (input.line > row || row - input.line > 16) return undefined;
    if (row === input.line && screen.cursorX < input.x) return undefined;
    let text = "";
    for (let y = input.line; y <= row; y += 1) {
      const line = screen.getLine(y);
      if (!line) return undefined;
      if (y > input.line && !line.isWrapped) return undefined;
      const from = y === input.line ? input.x : 0;
      const to = y === row ? screen.cursorX : this.terminal.cols;
      if (y === row) {
        const tail = line.translateToString(true, to);
        if (tail.length > erased || /[^ ]/u.test(tail) || screen.getLine(y + 1)?.isWrapped)
          return undefined;
      }
      text += line.translateToString(false, from, to);
    }
    return text;
  }

  #completionLine(erased = this.#completionErased): string | undefined {
    // A shell can erase with BS, space, BS, leaving an explicit blank beyond the cursor.
    return this.#typedLine(this.#marks, erased);
  }

  /**
   * Whether a trigger may type now: not at a password prompt, not into a
   * full-screen program, not over a line the user is typing (with Enter,
   * it would run).
   */
  get canSendFromTrigger(): boolean {
    return !(
      this.inputLocked ||
      this.terminal.buffer.active.type === "alternate" ||
      this.atSecretPrompt ||
      this.#typing
    );
  }

  /**
   * Whether the user has typed on the current line: keys since the last
   * Enter, Ctrl+C, Ctrl+D, or Ctrl+U.
   */
  #typing = false;
  #typingRevision = 0;

  #noteTyping(data: string): void {
    const end = Math.max(
      data.lastIndexOf("\r"),
      data.lastIndexOf("\n"),
      data.lastIndexOf("\u0003"),
      data.lastIndexOf("\u0004"),
      data.lastIndexOf("\u0015"),
    );
    const after = data.slice(end + 1);
    // Keys that type something: not a lone escape sequence such as an arrow.
    // oxlint-disable-next-line no-control-regex -- escape sequences are what is left out
    const typed = after.replaceAll(/\u001b(\[[0-9;?]*[ -/]*[@-~]|O.|.)/gu, "").length > 0;
    if (end >= 0 || typed) {
      this.#typing = typed;
      this.#typingRevision += 1;
    }
  }

  /**
   * Types keys another pane's user typed: a paste is bracketed or not as
   * this pane's shell asked, whatever the other one did.
   */
  typeShared(data: string): void {
    this.#whenWhole(data, () => {
      const pasted = pastedText(data);
      this.#typeInput(
        pasted === undefined ? data : asPaste(pasted, this.terminal.modes.bracketedPasteMode),
        { checkPaste: true },
      );
    });
  }

  /**
   * Runs `type`, which types `data`, behind the keys that wait while
   * a session or its scrollback is on its way.
   */
  #whenWhole(data: string, type: () => void): void {
    if (!(this.#adding || this.#unshown) || this.inputLocked || TERMINAL_REPLY.test(data)) {
      type();
      return;
    }
    const operation = this.#automatic;
    if (!operation) {
      this.#typedMeanwhile.push({ type });
      return;
    }
    if (operation.claimed) return;
    operation.claimed = true;
    this.#typedMeanwhile.push({
      type: () => this.withAutomaticInput(operation.admission, type),
      drop: () => operation.admission.finish(false),
    });
  }

  /**
   * Whether anything was typed, pasted or interrupted in this pane: keys,
   * snippets, broadcast, mouse reports. Answers xterm.js gives to a
   * program's queries do not count. A pane nobody used can close without
   * losing anything the person did.
   */
  get used(): boolean {
    return this.#used;
  }
  #used = false;

  #automatic:
    | { admission: AutomaticAdmission; session: TerminalSession; claimed: boolean }
    | undefined;

  /** Capture one synchronous type/interrupt call; deferred stages own its delivery. */
  withAutomaticInput(admission: AutomaticAdmission, deliver: () => void): void {
    const session = this.#session;
    if (!session || this.#disposed || this.#status.kind !== "running" || this.inputLocked) {
      admission.finish(false);
      return;
    }
    const previous = this.#automatic;
    const operation = { admission, session, claimed: false };
    this.#automatic = operation;
    try {
      deliver();
    } finally {
      this.#automatic = previous;
      if (!operation.claimed) admission.finish(false);
    }
  }

  #claimDelivery(): Delivery | undefined {
    const operation = this.#automatic;
    if (!operation) return undefined;
    operation.claimed = true;
    const { admission, session } = operation;
    const typingRevision = this.#typingRevision;
    return {
      drop: () => admission.finish(false),
      send: (data) =>
        new Promise<boolean>((resolve) => {
          this.#input.push({
            kind: "automatic",
            write: async () => {
              if (
                this.#session !== session ||
                this.#disposed ||
                this.#status.kind !== "running" ||
                this.inputLocked
              )
                return false;
              const sent = await admission.write(session, data);
              if (sent && this.#session === session && !this.#disposed) {
                // Keys typed while the write waited describe the newer line.
                if (this.#typingRevision === typingRevision) this.#noteTyping(data);
                this.#checkFill();
                this.#sent(data);
                this.#recorder?.input(data);
              }
              return sent;
            },
            finish: (sent) => {
              admission.finish(sent);
              resolve(sent);
            },
          });
        }),
    };
  }

  /** Ctrl+C at once, ahead of input held behind a paste question. */
  interrupt(): void {
    if (this.inputLocked || this.#automatic?.claimed || (this.#automatic && !this.#input.idle))
      return;
    if (this.#unshown) {
      this.#dropWaiting();
      this.#whenWhole("\u0003", () => this.interrupt());
      return;
    }
    if (!this.#automatic) this.#accepting = undefined;
    const delivery = this.#claimDelivery();
    this.#used = true;
    this.#dropWaiting();
    this.#clearPasteQueue();
    this.#deliver("\u0003", delivery);
  }

  /**
   * Sends `data` as typed keys, into the history as the user's own input
   * would go. Multi-line paste input asks when `terminal.paste` is `"ask"`;
   * programmatic calls such as startup snippets are not gated by
   * `terminal.paste`. When `broadcast` is set, pastes are held from
   * broadcast peers until this pane confirms and delivers them.
   */
  type(
    data: string,
    options?: {
      paste?: boolean;
      pasteConfirmed?: boolean;
      broadcast?: boolean;
    },
  ): void {
    this.#whenWhole(data, () =>
      this.#typeInput(data, {
        checkPaste: options?.paste === true,
        ...(options?.pasteConfirmed ? { pasteConfirmed: true } : {}),
        ...(options?.broadcast ? { broadcast: true } : {}),
      }),
    );
  }

  #typeInput(
    data: string,
    options?: {
      checkPaste?: boolean;
      pasteConfirmed?: boolean;
      broadcast?: boolean;
      accepted?: (() => void) | undefined;
    },
  ): void {
    this.#lastInteractionAt = Date.now();
    if (this.inputLocked || this.#automatic?.claimed || (this.#automatic && !data)) return;
    if (this.#accepting && !this.#automatic) {
      this.#accepting.follow.push(() => this.#typeInput(data, options));
      return;
    }
    const delivery = this.#claimDelivery();
    if (!TERMINAL_REPLY.test(data)) {
      this.#used = true;
      // A process-only agent has no status signal. Count input entered at
      // its displayed output, then wait for the same PTY to answer it.
      if (
        this.#spec.kind === "plain-agent" &&
        this.#status.kind === "running" &&
        this.#sessionParsed > 0
      ) {
        this.#awaitingAgentResponse = true;
      }
    }
    // Broadcast keys and snippets type on the line as the user's own do.
    if (!delivery) {
      this.#noteTyping(data);
      this.#checkFill();
    }
    const fromPaste = options?.checkPaste === true;
    const pasteConfirmed = options?.pasteConfirmed === true;
    const broadcast =
      options?.accepted ?? (options?.broadcast === true ? () => this.#onInput?.(data) : undefined);
    const asks =
      fromPaste && !pasteConfirmed && this.#config.paste === "ask" && isMultiLinePaste(data);
    if (this.#pasteQueue.length > 0) {
      if (asks) {
        this.#enqueuePaste(data, broadcast, delivery);
      } else {
        this.#pasteQueue.push({
          kind: "input",
          data,
          ...(delivery ? { delivery } : {}),
          ...(broadcast ? { broadcast } : {}),
        });
      }
      return;
    }
    if (asks) {
      this.#enqueuePaste(data, broadcast, delivery);
    } else {
      broadcast?.();
      this.#deliver(data, delivery);
    }
  }

  #deliver(data: string, delivery?: Delivery): void {
    if (delivery) {
      void delivery.send(data);
      return;
    }
    this.#sent(data);
    this.#recorder?.input(data);
    this.#input.push({ kind: "text", data });
  }

  #enqueuePaste(data: string, broadcast?: () => void, delivery?: Delivery): void {
    const request: PasteRequest = {
      text: pasteBody(data),
      lines: pasteLineCount(data),
    };
    this.#pasteQueue.push({
      kind: "paste",
      request,
      data,
      ...(delivery ? { delivery } : {}),
      ...(broadcast ? { broadcast } : {}),
    });
    this.#notify();
  }

  #clearPasteQueue(): void {
    if (this.#pasteQueue.length === 0) return;
    for (const entry of this.#pasteQueue) entry.delivery?.drop();
    this.#pasteQueue = [];
    this.#notify();
  }

  /** Pending multi-line paste confirmation, if any. For `useSyncExternalStore`. */
  getPasteRequest = (): PasteRequest | undefined => {
    const head = this.#pasteQueue[0];
    return head?.kind === "paste" ? head.request : undefined;
  };

  /**
   * Answers the pending multi-line paste confirmation; true sends the paste
   * and any input queued behind it, false drops the paste and discards input
   * queued behind it so a follow-up Enter never submits an unrelated prompt.
   */
  answerPaste(paste: boolean): void {
    const pending = this.#pasteQueue.shift();
    if (!pending || pending.kind !== "paste") return;
    if (paste && !this.#disposed && !this.inputLocked) {
      this.#flushHeldInput(pending.data, pending.broadcast, pending.delivery);
    } else pending.delivery?.drop();
    while (this.#pasteQueue[0]?.kind === "input") {
      const next = this.#pasteQueue.shift();
      if (paste && next && !this.#disposed && !this.inputLocked) {
        this.#flushHeldInput(next.data, next.broadcast, next.delivery);
      } else next?.delivery?.drop();
    }
    this.#notify();
    if (this.#pasteQueue.length === 0) this.focus();
  }

  #flushHeldInput(data: string, broadcast?: () => void, delivery?: Delivery): void {
    broadcast?.();
    this.#deliver(data, delivery);
  }

  /** Quiet notice when an OSC 52 request was denied by clipboard policy. */
  getClipboardBlocked = (): ClipboardBlocked | undefined => this.#clipboardBlocked;

  /** Hides the quiet clipboard-blocked notice in the status bar. */
  dismissClipboardNotice(): void {
    if (!this.#clipboardBlocked) return;
    this.#clipboardBlocked = undefined;
    this.#notify();
  }

  /** Allows OSC 52 clipboard access for this session (in memory) or for this saved host (in settings). */
  async allowClipboard(scope: "session" | "host"): Promise<void> {
    const blocked = this.#clipboardBlocked;
    if (!blocked || !this.#clipboardGate) return;
    if (scope === "session") {
      await this.#clipboardGate.allowSession(blocked.sessionId, blocked.access);
    } else {
      const updated = await this.#clipboardGate.allowHost(blocked.sessionId, blocked.access);
      this.#onClipboardHostAllowed?.(updated.hostId, updated.settings);
    }
    if (this.#clipboardBlocked?.sessionId === blocked.sessionId) {
      this.#clipboardBlocked = undefined;
      this.#notify();
    }
  }

  /** Queued terminal output can still parse after a replacement session opens. */
  #parsingCurrentOutput(): boolean {
    const parsing = this.#outputEpochs[0];
    return (
      !this.#disposed && !this.#checkpointWriting && (!parsing || parsing.epoch === this.#openEpoch)
    );
  }

  #handleOsc52(raw: string): void {
    if (!this.#parsingCurrentOutput()) return;
    const parsed = parseOsc52(raw);
    if (!parsed || parsed.payload.length > MAX_OSC52_PAYLOAD) return;
    const sessionId = this.#session?.id;
    const gate = this.#clipboardGate;
    if (parsed.payload === "?") {
      if (sessionId === undefined || !gate) return;
      void gate
        .osc52Read(sessionId)
        .then((outcome) => {
          if (this.#disposed || this.#session?.id !== sessionId) return;
          if (outcome.kind === "allowed") {
            const reply = `\u001b]52;${parsed.selection};${outcome.payload}\u001b\\`;
            this.#input.push({ kind: "text", data: reply });
          }
        })
        .catch(() => {});
      return;
    }
    if (!gate || (sessionId === undefined && !this.#opening)) return;
    // Only the payload is needed for writes. Retain a bounded suffix, so
    // the last permissible clipboard value is never replaced by an older one.
    while (
      this.#startupClipboard.length >= 64 ||
      this.#startupClipboardBytes + parsed.payload.length > MAX_OSC52_PAYLOAD
    ) {
      const removed = this.#startupClipboard.shift();
      if (removed === undefined) break;
      this.#startupClipboardBytes -= removed.length;
      this.#coalescedClipboard++;
    }
    this.#startupClipboard.push(parsed.payload);
    this.#startupClipboardBytes += parsed.payload.length;
    if (sessionId !== undefined) void this.#drainClipboard(sessionId);
  }

  async #drainClipboard(sessionId: string): Promise<void> {
    const epoch = this.#openEpoch;
    if (this.#clipboardWriterEpoch === epoch || !this.#clipboardGate) return;
    this.#clipboardWriterEpoch = epoch;
    const current = () =>
      !this.#disposed && this.#openEpoch === epoch && this.#session?.id === sessionId;
    try {
      while (current()) {
        if (this.#coalescedClipboard) {
          this.#clipboardSkipped = {
            sessionId,
            count: this.#coalescedClipboard + (this.#clipboardSkipped?.count ?? 0),
          };
          this.#notify();
          this.#coalescedClipboard = 0;
        }
        const payload = this.#startupClipboard.shift();
        if (payload === undefined) return;
        this.#startupClipboardBytes -= payload.length;
        try {
          // oxlint-disable-next-line no-await-in-loop -- Clipboard writes must complete in arrival order.
          const outcome = await this.#clipboardGate.osc52Write(sessionId, payload);
          if (!current()) return;
          if (outcome.kind === "allowed") {
            if (this.#clipboardBlocked) {
              this.#clipboardBlocked = undefined;
              this.#notify();
            }
          } else {
            const prev = this.#clipboardBlocked;
            this.#clipboardBlocked = {
              sessionId,
              hostId: outcome.hostId,
              access: "write",
              count: prev?.sessionId === sessionId ? prev.count + 1 : 1,
            };
            this.#notify();
          }
        } catch {
          /* Continue processing later requests when the clipboard is unavailable. */
        }
      }
    } finally {
      if (this.#clipboardWriterEpoch === epoch) this.#clipboardWriterEpoch = undefined;
    }
  }

  get status(): TerminalStatus {
    return this.#status;
  }

  /** The saved host's link status once this pane watches it: the source of host state. */
  get hostLink(): LinkView | undefined {
    return this.#link;
  }

  /** The current session's native output channel in a benchmark build. */
  get benchmarkChannel(): number | undefined {
    return this.#session?.benchmarkChannel;
  }

  /**
   * The session a page that takes this one's place should show here: the one
   * running, the one that ended on this screen, or one yet to be shown.
   */
  get keptSession(): string | undefined {
    return this.#session?.id ?? this.#ended?.id ?? this.#adopt ?? this.#replaced;
  }

  /** The backend's id for the session running now, if one is. */
  get sessionId(): string | undefined {
    return this.#session?.id;
  }

  /**
   * What the pane shows about filling a password: an offer at a prompt
   * (the saved host's login identity, its name `null` while the vault is
   * locked), a warning that the host showed what was typed, or why a fill
   * did not happen. For `useSyncExternalStore`.
   */
  getFill = (): FillState | undefined => this.#fill;

  /** Files the host sends: an offer, progress, or how it ended. For `useSyncExternalStore`. */
  getZmodem = (): ZmodemState | undefined => this.#zmodem?.state(this.#session?.id);

  #transferring(): boolean {
    const state = this.getZmodem();
    return state?.kind === "offered" || state?.kind === "moving";
  }

  /** The user's answer to the host's offer. */
  answerZmodem(accept: boolean): void {
    const id = this.#session?.id;
    if (id === undefined || !this.#zmodem) return;
    this.#zmodem.answer(id, accept).catch(ignoreEndedSession);
    this.focus();
  }

  cancelZmodem(): void {
    const id = this.#session?.id;
    if (id === undefined || !this.#zmodem) return;
    this.#zmodem.client.cancel(id).catch(ignoreEndedSession);
  }

  revealReceived(): void {
    this.#zmodem?.client.reveal().catch(ignoreEndedSession);
  }

  /** Hides how the last transfer ended. */
  dismissZmodem(): void {
    const id = this.#session?.id;
    if (id !== undefined) this.#zmodem?.dismiss(id);
    this.focus();
  }

  readonly #zmodem: ZmodemHub | undefined;
  readonly #stopZmodem: (() => void) | undefined;

  /**
   * Types the saved host's login password at the prompt the pane shows,
   * without Enter: the backend checks the prompt itself and sends it, the
   * view never sees it. In turn with keys already queued. `"locked"` when
   * the vault must be unlocked first.
   */
  async fillPassword(): Promise<"filled" | "locked" | "failed" | "none"> {
    const prompt = this.#fillPrompt();
    if (this.#fill?.kind !== "offer" || prompt === undefined || prompt.key !== this.#offered) {
      return "none";
    }
    this.#used = true;
    const seen = this.#parsedBytes;
    try {
      await new Promise<void>((resolve, reject) =>
        this.#input.push({
          kind: "secret",
          seen,
          done: (error) => (error === undefined ? resolve() : reject(error)),
        }),
      );
    } catch (error) {
      if (error instanceof SessionCommandError && error.code === "vault_locked") return "locked";
      if (error instanceof SessionCommandError && error.code === "cancelled") {
        // Output came since the prompt was read: look again, and offer
        // again if it still stands.
        this.#offered = undefined;
        this.#checkFill();
        return "failed";
      }
      this.#fill = { kind: "failed", message: messageOf(error), line: prompt.key };
      this.#notify();
      return "failed";
    }
    this.#filled?.dispose();
    this.#filled = this.#markRow(prompt.row);
    this.#filledText = prompt.text;
    this.#fill = undefined;
    this.#notify();
    // A real password prompt shows nothing of what is typed (or `*`s). A
    // host that shows it was not asking for a password: the user should
    // know, and clear the line (Ctrl+U) before pressing Enter.
    setTimeout(() => {
      if (this.#disposed) return;
      const now = this.#cursorTail();
      const added = now.text.startsWith(prompt.text)
        ? now.text.slice(prompt.text.length)
        : now.text;
      // The prompt's own row, by its marker: with scrollback full, another
      // line comes to sit at the same index.
      const filled = this.#filled;
      const same = filled !== undefined && !filled.isDisposed && filled.line === now.row;
      if (same && /[^\s*•●]/u.test(added)) {
        this.#fill = { kind: "echoed", line: this.#cursorTail().key };
        this.#notify();
      }
    }, ECHO_CHECK_MS);
    return "filled";
  }

  /** Bytes of the current session's output parsed so far. */
  #parsedBytes = 0;
  #fill: FillState | undefined;
  /** The prompt the offer is for. */
  #offered: string | undefined;
  /** The prompt last filled, by a marker on its row: not offered again. */
  #filled: IMarker | undefined;
  #filledText: string | undefined;
  #offerTimer: ReturnType<typeof setTimeout> | undefined;

  #markRow(row: number): IMarker | undefined {
    const buffer = this.terminal.buffer.active;
    return this.terminal.registerMarker(row - (buffer.baseY + buffer.cursorY));
  }

  /**
   * The last [`TAIL`] characters of the cursor's line, where it starts,
   * and a key for it. Reads only the rows the tail is in, however long the
   * line: O(TAIL + rows to its start).
   */
  #cursorTail(): { key: string; text: string; row: number } {
    const buffer = this.terminal.buffer.active;
    const cursor = buffer.baseY + buffer.cursorY;
    let start = cursor;
    for (let back = 0; back < 512 && start > 0 && buffer.getLine(start)?.isWrapped; back += 1) {
      start -= 1;
    }
    let text = "";
    for (let row = cursor; row >= start && text.length < TAIL; row -= 1) {
      text = (buffer.getLine(row)?.translateToString(row === cursor) ?? "") + text;
    }
    text = text.slice(-TAIL);
    return { key: `${start}:${text}`, text, row: start };
  }

  /** The prompt the vault may fill now, if the pane shows one. */
  #fillPrompt(): { key: string; text: string; row: number } | undefined {
    if (
      this.inputLocked ||
      !this.#session?.fillOffer ||
      this.#status.kind !== "running" ||
      this.terminal.buffer.active.type !== "normal" ||
      this.#typing
    ) {
      return undefined;
    }
    const tail = this.#cursorTail();
    if (!isPasswordPrompt(tail.text)) return undefined;
    // The same prompt, filled already: its row's marker still there.
    const filled = this.#filled;
    if (
      filled !== undefined &&
      !filled.isDisposed &&
      filled.line === tail.row &&
      this.#filledText === tail.text
    ) {
      return undefined;
    }
    return tail;
  }

  /**
   * Offers, or takes back the offer, as the cursor's line changes. The
   * backend is asked once the line has stood for [`OFFER_MS`]: a prompt
   * waits for its answer, a log line scrolling past does not. A warning
   * or a failure stays until the line changes. O(tail).
   */
  #checkFill(): void {
    const prompt = this.#fillPrompt();
    if (
      this.#fill !== undefined &&
      this.#fill.kind !== "offer" &&
      this.#fill.line !== (prompt?.key ?? this.#cursorTail().key)
    ) {
      this.#fill = undefined;
      this.#notify();
    }
    if (
      prompt === undefined &&
      this.#filled !== undefined &&
      this.#cursorTail().row !== this.#filled.line
    ) {
      // The cursor left the filled prompt: a later one, however alike, is new.
      this.#filled.dispose();
      this.#filled = undefined;
      this.#filledText = undefined;
    }
    const key = prompt?.key;
    if (key === this.#offered) return;
    this.#offered = key;
    clearTimeout(this.#offerTimer);
    if (this.#fill?.kind === "offer") {
      this.#fill = undefined;
      this.#notify();
    }
    const session = this.#session;
    if (key === undefined || !session?.fillOffer) return;
    this.#offerTimer = setTimeout(() => {
      if (this.#offered !== key || this.#fillPrompt()?.key !== key) return;
      session
        .fillOffer?.()
        .then((offer) => {
          if (this.#offered !== key || !offer) return;
          this.#fill = { kind: "offer", identity: offer.identity, login: offer.login };
          this.#notify();
        })
        .catch(() => {});
    }, OFFER_MS);
  }

  discardPendingHistory(): void {
    this.#recorder?.discard();
  }

  /** The recording of this pane in progress, if any. For `useSyncExternalStore`. */
  getRecording = (): RecordingView | undefined => this.#recording;

  /** Marks the pane as recording, or not, for its badge. */
  setRecording(recording: RecordingView | undefined): void {
    if (this.#recording === recording) return;
    this.#recording = recording;
    this.#notify();
  }

  /**
   * The screen as it is now, as text that draws it again: where a recording
   * begun now starts. The screen only: scrollback from before the user
   * asked to record stays out of it. O(screen).
   */
  screenSnapshot(): string {
    if (!this.#serialize) {
      this.#serialize = new SerializeAddon();
      this.terminal.loadAddon(this.#serialize);
    }
    // Between escape sequences, the state that follows is exact; in the
    // middle of one, the screen alone is still the best start there is.
    return (
      snapshot(this.terminal, this.#serialize, 0) ?? this.#serialize.serialize({ scrollback: 0 })
    );
  }

  get rendererKind(): "webgl" | "dom" {
    return this.#webgl ? "webgl" : "dom";
  }

  /** For `useSyncExternalStore`. */
  subscribe = (listener: Listener): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  getStatus = (): TerminalStatus => this.#status;

  getDesktopControl = () => this.#desktopControl;
  /**
   * The first checkpoint of a session shown again closes no gap, but without
   * one the person must be able to go on from a blank screen.
   */
  getScreenGap = () =>
    this.#screenGap && !this.#adding && (!this.#attached || this.#checkpointUnavailable);
  getCheckpointUnavailable = () => this.#checkpointUnavailable;

  resumeLiveOutput(): void {
    if (!this.#session || !this.#screenGap || !this.#checkpointUnavailable) return;
    this.#receiveCheckpoint(
      this.#lastPhysicalGrid ?? { cols: this.terminal.cols, rows: this.terminal.rows },
      "",
      [],
      this.#receivedEnd,
    );
  }

  /** `adds`: only the scrollback comes, and what the user sees is right. */
  #loseScreen(request = true, adds = false): void {
    if (this.#disposed) return;
    this.#checkpointPrefix = undefined;
    if (!adds && (!this.#screenGap || this.#adding)) this.#stopInput();
    if (this.#screenGap) {
      if (this.#screenReplay) {
        this.#ackDiscarded(this.#screenReplay.bytes);
        this.#screenReplay = undefined;
        this.#requestScreen();
      }
      return;
    }
    this.#screenGap = true;
    this.#screenEpoch += 1;
    this.#pendingGrids = 0;
    // Release the native flow-control window for bytes this view cannot render.
    // The process can then keep producing output for a fresh attachment.
    let discarded = 0;
    for (const frame of this.#gridPending.slice(this.#gridHead)) {
      if (frame instanceof Uint8Array) discarded += frame.byteLength;
    }
    this.#ackDiscarded(discarded);
    this.#gridPending = [];
    this.#gridHead = 0;
    this.#adding = adds;
    this.#clearGhost();
    this.#closeCompletion();
    this.#notify();
    if (request) this.#requestScreen();
  }

  /** Nobody can know what keys would do on a screen that is not right. */
  #stopInput(): void {
    this.#adding = false;
    if (!this.#unshown) this.#dropWaiting();
    this.#clearPasteQueue();
    this.#accepting = undefined;
    this.#input.clear();
    void this.invalidateInput();
    this.terminal.options.disableStdin = !this.#unshown;
  }

  /** Nothing is on its way any more that typed text could wait for. */
  #stopWaiting(): void {
    if (!this.#unshown) return;
    this.#unshown = false;
    this.#dropWaiting();
  }

  /** Types what waited for the screen, as it was typed. */
  #typeWaiting(): void {
    for (const { type } of this.#typedMeanwhile.splice(0)) type();
  }

  #typeAgain(
    raw: string,
    phone: { accepted: (() => void) | undefined } | undefined,
    pointer: boolean,
    heard: ((data: string) => void) | undefined,
  ): void {
    const listener = this.#onInput;
    if (heard) this.#onInput = heard;
    this.#phoneInput = phone;
    this.#fromPointer = pointer;
    try {
      this.terminal.input(encodedFor(raw, this.terminal.modes), true);
    } finally {
      this.#onInput = listener;
      this.#phoneInput = undefined;
      this.#fromPointer = false;
    }
  }

  #dropWaiting(): void {
    for (const { drop } of this.#typedMeanwhile.splice(0)) drop?.();
  }

  #requestScreen(): void {
    const session = this.#session;
    if (session?.recoverScreen) {
      void session.recoverScreen().catch((error: unknown) => {
        if (this.#disposed || this.#session !== session || !this.#screenGap || this.#screenReplay)
          return;
        if (error instanceof SessionCommandError && error.code === "unavailable") {
          this.#checkpointUnavailable = true;
          if (this.#adding || this.#unshown) {
            this.#stopWaiting();
            this.#stopInput();
          }
          this.#notify();
        } else {
          ignoreEndedSession(error);
        }
      });
    }
  }

  #receiveCheckpoint(
    size: GridSize,
    contents: string,
    prefix: number[],
    at: number,
    above?: ScreenAbove,
  ): void {
    this.#checkpointUnavailable = false;
    this.#lastPhysicalGrid = size;
    // A newly attached view receives its checkpoint before its first live byte.
    const adds = !!above?.shell;
    if (!this.#screenGap) this.#loseScreen(false, adds);
    else if (this.#adding && !adds) this.#stopInput();
    if (this.#screenReplay) this.#ackDiscarded(this.#screenReplay.bytes);
    this.#screenReplay = {
      size,
      contents,
      above: joinAbove(this.#screenReplay, above),
      writing: false,
      prefix: Uint8Array.from(prefix),
      at,
      following: [],
      bytes: 0,
    };
    this.#renderCheckpoint();
  }

  #renderCheckpoint(): void {
    const replay = this.#screenReplay;
    if (!replay || this.#checkpointWriting || this.#outputEpochs.length) return;
    this.#checkpointWriting = true;
    replay.writing = true;
    const shell = replay.above?.shell;
    if (shell) {
      // This screen once more, now with its scrollback: its marks too.
      this.#outputCounter = new MarkCounter(shell.numbered);
      this.#directoryReportsAllowed = true;
    } else {
      // The marks before it are on lines the checkpoint replaces. The shell's
      // own say where they are now, if they came with it.
      for (const { data } of this.#lateMarks?.shell.marks ?? []) this.#outputCounter.handle(data);
    }
    this.#lateMarks = undefined;
    this.#forgetBlocks();
    // Rows that go on from what is here leave the scrollback as it is.
    if (replay.above?.fresh !== false) this.terminal.reset();
    this.terminal.resize(replay.size.cols, replay.size.rows);
    this.#watchSize = replay.size;
    this.#orderedGrid = true;
    // Clear both parsers before the paint. The next live byte may complete
    // an escape sequence restored by this checkpoint.
    this.#lastSubmittedEpoch = this.#openEpoch;
    this.terminal.write(Uint8Array.of(0x18));
    // xterm.js lets the page go on between two writes only.
    const rows = replay.above?.rows ?? "";
    for (let at = 0; at < rows.length; at += ROWS_PIECE)
      this.terminal.write(rows.slice(at, at + ROWS_PIECE));
    this.terminal.write(replay.contents, () => {
      this.#checkpointWriting = false;
      if (this.#disposed) return;
      if (this.#screenReplay !== replay) {
        this.#renderCheckpoint();
        return;
      }
      this.#screenReplay = undefined;
      this.#checkpointPrefix = replay.prefix.length ? replay.prefix : undefined;
      this.#screenGap = false;
      this.#adding = false;
      this.#painted = true;
      // Nothing takes the text before the open is over.
      if (this.#session) this.#unshown = false;
      // The offset the backend compares a password fill with.
      this.#parsedBytes = replay.at;
      this.#replayPainted(replay);
      for (const frame of replay.following) {
        if (!(frame instanceof Uint8Array)) this.#pendingGrids++;
        this.#write(frame);
      }
      this.terminal.options.disableStdin = this.#screenLocked;
      this.#notify();
      if (!this.#unshown) this.#typeWaiting();
      // The pane may have another size than the page the session came from. It
      // is measured once the notice about the old screen is gone.
      if (this.#host) this.#scheduleFit();
      else this.#resizeSession();
      this.#settleExit();
    });
  }

  #settleExit(): void {
    const exit = this.#exitAfterReplay;
    this.#exitAfterReplay = undefined;
    exit?.();
  }

  /**
   * The checkpoint is on the screen. What it shows happened before: no rule
   * reads it, and a password prompt in it is not offered again.
   */
  #replayPainted(replay: { at: number; above: ScreenAbove | undefined }): void {
    this.#watcher?.skip();
    clearTimeout(this.#offerTimer);
    this.#offered = undefined;
    this.#filled?.dispose();
    this.#filled = undefined;
    this.#filledText = undefined;
    if (this.terminal.buffer.active.type === "normal") {
      const tail = this.#cursorTail();
      if (isPasswordPrompt(tail.text)) {
        this.#filled = this.#markRow(tail.row);
        this.#filledText = tail.text;
      }
    }
    const attached = this.#attached;
    this.#attached = undefined;
    // Those that came with the checkpoint itself are on its screen for sure.
    const told = replay.above?.shell;
    if (told) this.#lateMarks = { shell: told, placed: true };
    else if (attached)
      this.#lateMarks = { shell: attached.shell, placed: replay.at === attached.at };
    else return;
    if (this.terminal.buffer.active.type === "normal") this.#readLateMarks();
  }

  /** What the session said before this view came, apart from its screen. */
  #receiveAttached(state: AttachedState): void {
    const { shell } = state;
    this.#attached = state;
    // Someone may have typed in it before.
    this.#used = true;
    this.#sentSize = state.size;
    this.#receivedEnd = state.at;
    this.#parsedBytes = state.at;
    this.#inputEpoch = Math.max(this.#inputEpoch, state.inputEpoch);
    this.#outputCounter = new MarkCounter(shell.numbered);
    this.#title = shell.title === null ? "" : sanitizeTitle(shell.title);
    this.#integratedShell = shell.program === null ? undefined : integratedShell(shell.program);
    // How the shell spells this machine's name is learnt from its first
    // prompt only, which went by unless the backend kept what it said.
    this.#firstDirectoryPrompt = false;
    this.#initialDirectoryHost =
      shell.firstFolder === null ? undefined : directoryReport(shell.firstFolder)?.authority;
    this.#notify();
  }

  // xterm 6 drops some scalars when a saved continuation byte is 0x80.
  // Complete the checkpoint's single partial scalar before handing it to xterm.
  #finishCheckpointPrefix(chunk: Uint8Array): Uint8Array {
    const prefix = this.#checkpointPrefix;
    if (!prefix) return chunk;
    const lead = prefix[0]!;
    const width = lead < 0xe0 ? 2 : lead < 0xf0 ? 3 : 4;
    const tail = chunk.subarray(0, width - prefix.length);
    const invalid = tail.findIndex((byte) => (byte & 0xc0) !== 0x80);
    if (invalid !== -1) {
      // Match xterm: discard the incomplete scalar and parse the new starter.
      this.#checkpointPrefix = undefined;
      return chunk.subarray(invalid);
    }
    const joined = new Uint8Array(prefix.length + tail.length);
    joined.set(prefix);
    joined.set(tail, prefix.length);
    if (joined.length === width) {
      this.#checkpointPrefix = undefined;
      this.terminal.write(joined);
    } else {
      this.#checkpointPrefix = joined;
    }
    return chunk.subarray(tail.length);
  }

  async takeControl(): Promise<void> {
    const session = this.#session;
    const state = this.#desktopControl;
    if (
      this.#screenGap ||
      !session?.takeControl ||
      !state ||
      state.local ||
      state.pending ||
      this.#status.kind !== "running"
    )
      return;
    const request = { local: false, revision: state.revision, pending: true };
    this.#desktopControl = request;
    this.#notify();
    try {
      // The host's role stream confirms success. A delayed reply has no authority.
      await session.takeControl(request.revision);
    } catch (error) {
      if (this.#disposed || this.#session !== session || this.#desktopControl !== request) return;
      this.#desktopControl = { local: false, revision: state.revision, error: errorMessage(error) };
      this.#notify();
    }
  }

  /** The folder the shell's prompt reported (OSC 7), for a shell pane. */
  get folder(): string | undefined {
    if (!SHELL_KINDS.has(this.#spec.kind)) return undefined;
    return placeOf(this.#promptDirectory?.path) || undefined;
  }

  /** Whether the pane runs a shell, so it can report a folder. */
  get hasShell(): boolean {
    return SHELL_KINDS.has(this.#spec.kind);
  }

  /**
   * The folder the shell's last prompt reported, checked for what the app
   * opens without a click (the Files tree follows it). It holds while a
   * command runs and changes only at the next prompt.
   */
  get trustedFolder(): string | undefined {
    if (!SHELL_KINDS.has(this.#spec.kind)) return undefined;
    const dir = this.#shellFolder;
    // Only the shell's own machine: a nested SSH session reports another one.
    if (
      !dir ||
      (dir.authority !== "" &&
        dir.authority !== "localhost" &&
        dir.authority !== this.#initialDirectoryHost)
    )
      return undefined;
    // A backslash outside the `/C:/` drive form could name a network share
    // (`/\server\share`), which output in the terminal must never make
    // the app open.
    if (dir.path.includes("\\")) return undefined;
    return placeOf(dir.path) || undefined;
  }

  /** The finished command at a point of the screen, for its hover actions. */
  blockAtPoint(clientX: number, clientY: number): BlockView | undefined {
    const screen = this.terminal.element?.querySelector(".xterm-screen");
    if (!screen || !SHELL_KINDS.has(this.#spec.kind)) return undefined;
    if (this.terminal.buffer.active.type !== "normal") return undefined;
    const rect = screen.getBoundingClientRect();
    const { height } = this.cellSize();
    if (height <= 0 || clientX < rect.left || clientX > rect.right) return undefined;
    if (clientY < rect.top || clientY > rect.bottom) return undefined;
    const viewport = this.terminal.buffer.active.viewportY;
    const line = viewport + Math.floor((clientY - rect.top) / height);
    const block = this.#blocks.at(line);
    return block && this.#view(block);
  }

  /**
   * The record a command goes to, which learns the command's full output
   * when it was kept: blocks of this open offer it.
   */
  #beginRecord(
    begin: () => ((entry: RecordedCommand) => Promise<FullOutputSpec | null> | void) | undefined,
  ): ((entry: RecordedCommand) => void) | undefined {
    const record = begin();
    if (!record) return undefined;
    const epoch = this.#openEpoch;
    return (entry) => {
      const kept = record(entry);
      const ordinal = entry.mark?.ordinal;
      if (ordinal === undefined || !kept) return;
      void kept.then(
        (output) => {
          if (output && !this.#disposed) this.#keepOutput(`${epoch}:${ordinal}`, output);
        },
        () => {},
      );
    };
  }

  #keepOutput(key: string, output: FullOutputSpec): void {
    this.#keptOutputs.set(key, output);
    for (const old of this.#keptOutputs.keys()) {
      if (this.#keptOutputs.size <= MAX_KEPT_OUTPUTS) break;
      this.#keptOutputs.delete(old);
    }
    this.#notify();
  }

  /** Shows block `id`'s full output, when it was kept. */
  openBlockOutput(id: number): void {
    const block = this.#blocks.blocks.find((b) => b.id === id);
    const output = block?.outputKey && this.#keptOutputs.get(block.outputKey);
    if (!block || !output) return;
    const title = this.#blockText(id, "command")?.split("\n")[0] ?? "";
    this.#openOutput?.(output, title);
  }

  /**
   * The command a keyboard copy would take, when its full output was kept;
   * else the last one whose was.
   */
  get outputTarget(): BlockView | undefined {
    const target = this.copyTarget;
    if (target?.fullOutput) return target;
    if (!SHELL_KINDS.has(this.#spec.kind)) return undefined;
    const block = this.#blocks.blocks.findLast(
      (b) => b.outputKey !== undefined && this.#keptOutputs.has(b.outputKey),
    );
    return block && this.#view(block);
  }

  #view(block: CommandBlock): BlockView {
    const first = block.command.line;
    const fullOutput = block.outputKey ? this.#keptOutputs.get(block.outputKey) : undefined;
    const last = lastLine(block);
    // Without a trailing newline the next command can own the final output
    // row. Keep that row in the copied text, but out of the hover target.
    const shared = block.endX > 0 && this.#blocks.at(last) !== block;
    return {
      ...(fullOutput ? { fullOutput } : {}),
      id: block.id,
      firstRow: first - this.terminal.buffer.active.viewportY,
      rows: last - first + (shared ? 0 : 1),
      place: placeOf(block.folder),
      time: block.ms === undefined ? undefined : runTime(block.ms),
      exit: block.exit,
      // From the marks alone: reading the output could mean thousands of lines per pointer move.
      hasOutput: block.output
        ? block.output.line < block.end.line || block.endX > 0
        : block.end.line > block.command.line + 1,
    };
  }

  /** Whether the pane can move between its commands: a shell's normal screen with a finished one. */
  get canJump(): boolean {
    return (
      SHELL_KINDS.has(this.#spec.kind) &&
      this.terminal.buffer.active.type === "normal" &&
      this.#blocks.blocks.length > 0
    );
  }

  /**
   * Scrolls the previous (-1) or next (1) command to the top and chooses its
   * block. It counts from the chosen block, else from the top of the view;
   * a view that follows the output counts from below the last command. Past
   * the last command the view goes back to the end. Says whether the pane
   * could jump. O(b).
   */
  jumpToCommand(step: -1 | 1): boolean {
    if (!this.canJump) return false;
    const buffer = this.terminal.buffer.active;
    const blocks = this.#blocks.blocks;
    const chosen = blocks.find((block) => block.id === this.#chosen);
    const following = buffer.viewportY >= buffer.baseY;
    let from = buffer.viewportY;
    if (chosen) from = chosen.command.line;
    // Following the output, there is nothing after it; back is the last command.
    else if (following && step > 0) return true;
    else if (following) from = Number.POSITIVE_INFINITY;
    const target =
      step < 0
        ? blocks.findLast((block) => block.command.line < from)
        : blocks.find((block) => block.command.line > from);
    if (target) {
      this.showBlock(target.id);
      return true;
    }
    if (step > 0) {
      this.terminal.scrollToBottom();
      this.#choose(undefined);
    }
    return true;
  }

  /** Scrolls block `id`'s command line to the top and chooses the block. */
  showBlock(id: number): void {
    const block = this.#blocks.blocks.find((b) => b.id === id);
    if (!block) return;
    this.terminal.scrollToLine(block.command.line);
    this.#choose(id);
  }

  /** After a reset: the buffer's lines hold new text, so no mark stands where it was. */
  #forgetBlocks(): void {
    this.#blocks.dispose();
    this.#taskPorts.reset();
    // The line being typed is marked again at the next prompt.
    this.#marks.dispose();
    this.#stickyText = undefined;
    this.#choose(undefined);
    this.#notify();
  }

  /** A scroll that takes the chosen block out of view ends the choice. */
  #keepChoiceInView(): void {
    if (this.#chosen === undefined) return;
    const block = this.#blocks.blocks.find((b) => b.id === this.#chosen);
    if (!block) return;
    const buffer = this.terminal.buffer.active;
    const bottom = buffer.viewportY + this.terminal.rows - 1;
    if (lastLine(block) < buffer.viewportY || block.command.line > bottom) this.#choose(undefined);
  }

  #choose(id: number | undefined): void {
    if (this.#chosen === id) return;
    this.#chosen = id;
    for (const listener of this.#chosenListeners) listener();
  }

  /** Calls `listener` when a jump chooses a block or the choice ends. */
  onChosen(listener: () => void): () => void {
    this.#chosenListeners.add(listener);
    return () => this.#chosenListeners.delete(listener);
  }

  /** The block a jump chose, until a key goes to the shell or the block goes. */
  get chosenBlock(): BlockView | undefined {
    if (this.terminal.buffer.active.type !== "normal") return undefined;
    const block = this.#blocks.blocks.find((b) => b.id === this.#chosen);
    return block && this.#view(block);
  }

  /**
   * The block whose rows run past the top of the view while its command line
   * is above it, with that line, for a header that keeps it in sight. O(b).
   */
  stickyBlock(): { block: BlockView; command: string } | undefined {
    if (!this.canJump) return undefined;
    const top = this.terminal.buffer.active.viewportY;
    const block = this.#blocks.at(top);
    if (!block || block.command.line >= top) return undefined;
    // Read once per block: this runs on every write while the header shows.
    if (this.#stickyText?.id !== block.id) {
      const lines = this.#blockText(block.id, "command")?.split("\n") ?? [];
      const first = lines[0] ?? "";
      this.#stickyText = { id: block.id, text: lines.length > 1 && first ? `${first} …` : first };
    }
    const command = this.#stickyText.text;
    return command ? { block: this.#view(block), command } : undefined;
  }

  /** The header's command line, by block. */
  #stickyText: { id: number; text: string } | undefined;

  /** The block a keyboard copy takes: the chosen one, else the last. */
  get copyTarget(): BlockView | undefined {
    if (this.terminal.buffer.active.type !== "normal") return undefined;
    const blocks = this.#blocks.blocks;
    const block = blocks.find((b) => b.id === this.#chosen) ?? blocks.at(-1);
    return SHELL_KINDS.has(this.#spec.kind) && block ? this.#view(block) : undefined;
  }

  /** The pane's find: what the find bar shows and does. */
  readonly find: TerminalFind;

  /**
   * Opens the find bar, or takes the focus back to it. A selection on one
   * line becomes the term when the bar opens or the terminal has the focus;
   * otherwise the term stays, so finding again from the bar keeps what was
   * typed there.
   */
  openFind(): void {
    const fromTerminal =
      !this.find.state.open || this.terminal.element?.contains(document.activeElement) === true;
    const selected = fromTerminal ? this.terminal.getSelection() : "";
    const taken = selected && !/[\r\n]/u.test(selected) ? selected : undefined;
    // In regular-expression mode the selection is found as it reads.
    this.find.open(taken && this.find.state.regex ? escapeTerm(taken) : taken);
  }

  /** Closes the find bar and gives the terminal the focus again. */
  closeFind(): void {
    this.find.close();
    this.focus();
  }

  /** The block "In this command" searches: the chosen one, else the one at the top of the view, else the last. */
  #findBlock(): number | undefined {
    if (!this.canJump) return undefined;
    const blocks = this.#blocks.blocks;
    const block =
      blocks.find((b) => b.id === this.#chosen) ??
      this.#blocks.at(this.terminal.buffer.active.viewportY) ??
      blocks.at(-1);
    return block?.id;
  }

  getBlockCopy = (): BlockCopyFeedback | undefined => this.#blockCopy;

  clearBlockCopy(feedback: BlockCopyFeedback): void {
    if (this.#blockCopy === feedback) {
      this.#blockCopy = undefined;
      this.#notify();
    }
  }

  #receiveControl(local: boolean, revision: number, size?: GridSize): void {
    const previous = this.#desktopControl;
    // A streamed change can beat the subscription's initial reply.
    if (previous && revision < previous.revision) return;
    if (!this.#orderedGrid) {
      this.#watchSize = local ? undefined : size;
      if (!local && size) this.terminal.resize(size.cols, size.rows);
    }
    if (previous?.revision === revision) return;
    this.#desktopControl = { local, revision };
    if (!local || revision > (previous?.revision ?? 0) + 1) {
      this.#clearPasteQueue();
      this.#accepting = undefined;
      this.#closeCompletion();
      this.#clearGhost();
      this.#input.clear();
      void this.invalidateInput();
    }
    this.terminal.options.disableStdin = this.#screenLocked;
    if (revision !== 0) {
      this.#checkFill();
      // A peer may have resized the PTY while the local grid stayed the same.
      this.#sentSize = undefined;
      if (local) {
        if (this.#host) this.#fitGrid();
        this.#resizeSession();
      }
    }
    this.#notify();
  }

  /** Both controls report their latest copy in the pane that owns the block. */
  async copyBlock(id: number, part: "command" | "output"): Promise<BlockCopyFeedback["result"]> {
    const attempt = ++this.#blockCopyAttempt;
    if (this.#blockCopy) this.clearBlockCopy(this.#blockCopy);
    const text = this.#blockText(id, part);
    let result: BlockCopyFeedback["result"] = "blank";
    if (text?.trim()) {
      try {
        await this.#writeBlockText(text);
        result = "copied";
      } catch {
        result = "failed";
      }
    }
    if (attempt === this.#blockCopyAttempt && !this.#disposed) {
      this.#blockCopy = { attempt, id, part, result };
      this.#notify();
    }
    return result;
  }

  /** A block's command as typed, or its output, from the buffer. */
  #blockText(id: number, part: "command" | "output"): string | undefined {
    const block = this.#blocks.blocks.find((b) => b.id === id);
    if (!block) return undefined;
    if (part === "command") {
      const until = block.output ? block.output.line : block.command.line + 1;
      return this.#bufferText(block.command.line, block.commandX, until);
    }
    const from = block.output ? block.output.line : block.command.line + 1;
    return this.#bufferText(from, 0, block.end.line, block.endX);
  }

  /** Text of buffer lines `from` (at column `fromX`) up to `to` (to its column `toX`), wrapped rows joined. */
  #bufferText(from: number, fromX: number, to: number, toX = 0): string {
    // Blocks live on the normal screen, also while a full-screen program has the other.
    const buffer = this.terminal.buffer.normal;
    const lines: string[] = [];
    const lastY = toX > 0 ? to : to - 1;
    for (let y = Math.max(0, from); y <= lastY; y += 1) {
      const line = buffer.getLine(y);
      if (!line) break;
      const start = y === from ? fromX : 0;
      // xterm skips unused end cells but keeps a written space at a soft wrap.
      const text = line.translateToString(true, start, y === to ? toX : undefined);
      if (line.isWrapped && lines.length > 0) lines[lines.length - 1] += text;
      else lines.push(text);
    }
    return lines.join("\n").trimEnd();
  }

  /** The question waiting for the user, if any. For `useSyncExternalStore`. */
  getPrompt = (): PromptKind | undefined => this.#prompts[0]?.prompt;

  /** Whether the saved host behind this terminal is tagged `prod`: a visual cue only. */
  get prod(): boolean {
    return this.#prodMark?.prod() ?? false;
  }

  /** For `useSyncExternalStore`: changes when the host's tags change. */
  subscribeProd = (listener: Listener): (() => void) =>
    this.#prodMark?.subscribe(listener) ?? (() => {});

  /** Answers the question `getPrompt` returned. */
  answer(answer: AnswerSpec): void {
    const pending = this.#prompts.shift();
    if (!pending) return;
    pending.resolve(answer);
    this.#notify();
    if (this.#prompts.length === 0) this.focus();
  }

  #folderTrial:
    | {
        spec: Extract<SessionSpec, { kind: "local" | "host" }> & { folder: string };
        confirmed: () => void;
      }
    | undefined;

  get repairFolder(): string {
    const spec = this.#folderTrial?.spec ?? this.spec;
    return spec.kind === "host" || spec.kind === "local" ? (spec.folder ?? "") : "";
  }

  /** A candidate is sent only to the opener. Workspace saves still see the last
   * persisted specification until that native open succeeds. */
  retryInFolder(folder: string, confirmed: () => void): string | undefined {
    if (new TextEncoder().encode(folder).length > MAX_PATH_BYTES) {
      return `Enter a folder of at most ${MAX_PATH_BYTES} UTF-8 bytes.`;
    }
    if (
      (this.#spec.kind !== "host" && this.#spec.kind !== "local") ||
      this.#status.kind !== "failed" ||
      this.#opening ||
      this.#disposed
    )
      return undefined;
    this.#folderTrial = { spec: { ...this.#spec, folder }, confirmed };
    // The folder is for a new shell, not for the one that may still run.
    this.#replaced = this.#adopt;
    this.#adopt = undefined;
    this.retry();
    return undefined;
  }

  /**
   * Opens the session again after it failed to start or lost its
   * connection. `focus: false` leaves the keyboard where it is, for a retry
   * started from outside the pane.
   */
  retry(options?: { readonly focus?: boolean }): void {
    // A lost agent starts again only through [`startNewAgent`].
    if (this.#status.kind === "failed" && this.#status.agentLost === true) return;
    this.#reopen(options);
  }

  #reopen(options?: { readonly focus?: boolean }): void {
    if (this.#disposed || this.#status.kind !== "failed" || this.#opening) return;
    // After a lost connection the screen is the user's work: keep it,
    // through as many retries as it takes.
    this.#afterLoss = this.#status.afterLoss === true;
    if (!this.#afterLoss) {
      this.terminal.reset();
      this.#forgetBlocks();
    }
    this.#setStatus({ kind: "starting" });
    this.#open();
    if (options?.focus !== false) this.focus();
  }

  /**
   * Whether this pane is left without its shell on this computer: the session
   * was lost, or could not be found and may still run.
   */
  get offersNewShell(): boolean {
    if (this.#spec.kind !== "local") return false;
    const status = this.#status;
    return (status.kind === "exited" && status.lost === true) || this.mayStillRun;
  }

  /** Nobody could tell whether the session of this pane runs. A retry asks again. */
  get mayStillRun(): boolean {
    return this.#status.kind === "failed" && this.#adopt !== undefined;
  }

  /** A new session is on its way, whose id this terminal does not know yet. */
  get creating(): boolean {
    return this.#opening && this.#adopt === undefined;
  }

  /** A session it was made for is yet to be shown, or to be found at all. */
  get seeking(): boolean {
    return this.#status.kind === "starting" && this.#adopt !== undefined;
  }

  /**
   * Opens a new shell in the folder and the place of the one that was lost,
   * below what it showed. Only the person asks for it.
   */
  startNewShell(): void {
    if (this.#disposed || this.#opening || !this.offersNewShell) return;
    this.terminal.write(`${plainModes(this.terminal)}\r\n\u001b[2m[new shell]\u001b[0m\r\n`);
    this.#clearPasteQueue();
    this.#clipboardBlocked = undefined;
    this.#closeCompletion();
    this.#input.clear();
    this.#replaced = this.mayStillRun ? this.#adopt : undefined;
    this.#adopt = undefined;
    this.#afterLoss = true;
    this.#setStatus({ kind: "starting" });
    this.#open();
    this.focus();
  }

  /** The project picker confirmed a new path. Let the opener resolve it from the project. */
  retryInProjectFolder(): void {
    if (this.#disposed || this.#status.kind !== "failed" || this.#opening) return;
    this.#folderTrial = undefined;
    if (this.#status.projectFolder) {
      // The folder is for a new shell, not for the one that may still run.
      this.#replaced = this.#adopt;
      this.#adopt = undefined;
    }
    this.retry();
  }

  /** What to call this terminal before a program sets a title. */
  get defaultTitle(): string {
    switch (this.spec.kind) {
      case "plain-agent":
        return this.spec.label;
      case "host":
      case "telnet":
      case "mosh":
        return this.spec.label;
      case "serial":
        return describePort(this.spec.port);
      case "unavailable":
        return this.spec.label;
      default:
        return "Terminal";
    }
  }

  /** The title the shell or program set with OSC 0 or 2, or "" if none. */
  get title(): string {
    return this.#title;
  }

  /**
   * The agent CLI a plain local shell runs in front of it, by the agents
   * list's name (`Claude Code`), for the tab's mark; `undefined` for none.
   */
  get foregroundAgent(): string | undefined {
    if (this.#owner !== "observer") return this.#foreground?.agent;
    const pane = this.#session && this.#paneObserver?.pane(this.#session.id);
    if (!pane) return undefined;
    return agentName(pane.kind === "run" ? pane.row.cliId : pane.cliId);
  }

  /** Which detector owns the pane now, for tests and diagnostics. */
  get detector(): "legacy" | "pending" | "observer" | "managed" {
    return this.#owner;
  }

  /**
   * Follows the observer's changes for the mark. An observer that stops
   * (a rollback) hands the pane back to the legacy path.
   */
  #followObserver(): (() => void) | undefined {
    return this.#paneObserver?.subscribe(() => {
      if (this.#owner === "observer" && !this.#paneObserver?.active) this.#own(null);
      else this.#notify();
    });
  }

  #legacyWatch(): ForegroundWatch {
    return new ForegroundWatch(
      () => this.#session?.foreground?.() ?? Promise.resolve({ running: false, agent: null }),
      () => this.#notify(),
    );
  }

  #poke(): void {
    if (this.#owner === "pending") this.#pokedWhilePending = true;
    else this.#foreground?.poke();
  }

  /**
   * Reads which detector owns a new session's pane. The backend decided it
   * in the attach path; until the answer comes the legacy watch waits, so
   * no two detectors read one pane.
   */
  #claim(session: TerminalSession): void {
    const observer = this.#paneObserver;
    // Only a local shell has the legacy watch, and only This computer's
    // processes are the observer's to read.
    if (!observer?.active || this.#spec.kind !== "local") return;
    this.#owner = "pending";
    void observer
      .detector(session.id)
      .catch(() => null)
      .then((claim) => {
        if (!this.#disposed && this.#session === session) this.#own(claim);
      });
  }

  /**
   * Hands the pane to the detector that owns its session. The observer and
   * the managed path dispose the legacy watch; a session no detector claims
   * keeps the legacy path. A pane the observer owned that goes back to the
   * legacy path (a rollback) stops reading the observer's rows and gets the
   * legacy watch back, once.
   */
  #own(claim: PaneDetectorView | null): void {
    // A claim answered after the store stopped (a rollback while it was
    // pending) is stale: the stopped store sends nothing more, so the pane
    // keeps the legacy watch and replays a held submit once.
    const owner = this.#paneObserver?.active ? (claim?.detector ?? "legacy") : "legacy";
    const poked = this.#pokedWhilePending;
    this.#pokedWhilePending = false;
    if (owner === "legacy") {
      this.#stopObserving?.();
      this.#stopObserving = undefined;
      this.#foreground ??= this.#legacyWatch();
      this.#owner = "legacy";
      if (poked) this.#foreground.poke();
    } else {
      this.#foreground?.dispose();
      this.#foreground = undefined;
      if (owner === "observer") this.#stopObserving ??= this.#followObserver();
      else {
        this.#stopObserving?.();
        this.#stopObserving = undefined;
      }
      this.#owner = owner;
    }
    this.#notify();
  }

  /**
   * Lets the app handle its own shortcuts before xterm.js sees the key.
   * `handle` returns true when it consumed the event.
   */
  setKeyHandler(handle: (event: KeyboardEvent) => boolean): void {
    this.terminal.attachCustomKeyEventHandler(
      (event) =>
        !(
          event.type === "keydown" &&
          !composing(event) &&
          (this.#completionKey(event) || this.#ghostKey(event) || handle(event))
        ),
    );
  }

  /** The highlight sets, or the host's list of them, changed. */
  refreshHighlights(): void {
    this.#highlighter?.refresh();
    this.#watcher?.refresh();
  }

  /**
   * The Terminal settings of this pane's host changed. Font, size, line
   * height, cursor and colour scheme apply now; the options that change the
   * cell size are set together and followed by one fit, so the session hears
   * one resize. Scrollback and shell integration stay what the session
   * started with (see `takeConfig`).
   */
  #configChanged(): void {
    if (this.#disposed) return;
    const next = takeConfig(this.#config, this.#feed.current(), this.#started);
    const plan = planConfig(this.#config, next);
    this.#config = next;
    if (this.#suggestions) void this.#refreshGhost();
    Object.assign(this.terminal.options, plan.options);
    this.#markLigatures();
    if (plan.domRenderer) this.#retireWebgl();
    if (plan.refit && this.#host) {
      this.#fitGrid();
      this.#resizeSession();
    }
  }

  /** Lets the stylesheet draw ligatures, or not, on this terminal. */
  #markLigatures(): void {
    this.terminal.element?.setAttribute("data-ligatures", this.#config.ligatures ? "on" : "off");
  }

  /** Re-reads the theme tokens, after the app switches light or dark. */
  refreshTheme(): void {
    if (this.#host) {
      this.terminal.options.theme = themeFrom(this.#host);
      this.find.redraw();
    }
  }

  /**
   * Marks the keys a pointer event makes, so they are not broadcast: only
   * while that event is dispatched. Capture sets the flag before xterm.js
   * turns the event into keys, and bubbling clears it after, so text an
   * IME commits on its own timer just before a click is still broadcast.
   * A timer clears it too, in case xterm.js stops the event.
   */
  #watchPointer(): void {
    const element = this.terminal.element;
    if (!element) return;
    const set = () => {
      this.#fromPointer = true;
      setTimeout(clear, 0);
    };
    const clear = () => {
      this.#fromPointer = false;
    };
    for (const type of ["wheel", "mousedown", "mouseup", "click"]) {
      element.addEventListener(type, set, { capture: true, passive: true });
      element.addEventListener(type, clear, { passive: true });
    }
  }

  /** Shows the terminal in `host`. Opens the session on the first call. */
  attach(host: HTMLElement): void {
    if (this.#disposed) {
      return;
    }
    if (this.#host && this.#host !== host) {
      this.detach();
    }
    this.#host = host;
    this.terminal.options.theme = themeFrom(host);
    if (this.terminal.element) {
      host.append(this.terminal.element);
    } else {
      this.terminal.open(host);
      syncViewport(this.terminal);
      if (isWebKitGtk(globalThis.navigator?.userAgent ?? "")) {
        optimizeWebKitScrollback(this.terminal);
      }
      this.#markLigatures();
      this.#watchPointer();
      const { textarea } = this.terminal;
      if (textarea) {
        this.#stopImeFix = startUnannouncedCompositions(textarea);
        if (this.terminal.element) this.#pin = new TextareaPin(this.terminal.element, textarea);
      }
    }
    this.#acquireWebgl();
    this.#highlighter?.wake();
    this.#fitGrid();
    // The app's frame may still be laid out in this task and give its side
    // panels their room. A session that runs must not hear of the size before
    // that: its program would draw twice, and some clear what was above.
    queueMicrotask(() => {
      if (this.#disposed || this.#host !== host) return;
      this.#fitGrid();
      this.#resizeSession();
    });
    this.#observer = new ResizeObserver(() => this.#scheduleFit());
    this.#observer.observe(host);
    if (!this.#started) {
      this.#started = true;
      this.#open();
    }
    this.#syncFind();
  }

  /** The pane is out of sight (true), as a maximised tab's other pane or under the editor. */
  setUnseen(unseen: boolean): void {
    if (unseen === this.#unseen) return;
    this.#unseen = unseen;
    this.#syncFind();
  }

  #unseen = false;

  /** The find runs while the terminal is in the page and in sight. */
  #syncFind(): void {
    this.find.setAttached(this.#host !== undefined && !this.#unseen);
  }

  /** An ordinary shell, serial connection or agent process stays alive after its tab leaves the view. */
  get keepsProcessOnSwitch(): boolean {
    return (
      this.#started &&
      (this.mayStillRun ||
        ["starting", "running", "cached", "away"].includes(this.getStatus().kind))
    );
  }

  /** Removes the terminal from its host. The session keeps running. */
  detach(): void {
    this.find.setAttached(false);
    this.#observer?.disconnect();
    this.#observer = undefined;
    cancelAnimationFrame(this.#frame);
    this.terminal.element?.remove();
    this.#host = undefined;
  }

  /** Focuses the terminal, unless a prompt is open: the prompt keeps focus. */
  focus(): void {
    if (this.#prompts.length > 0 || this.#pasteQueue.length > 0) return;
    this.terminal.focus();
  }

  /** Closes the session and frees the terminal. The controller is unusable after. */
  dispose(): void {
    if (this.#disposed) {
      return;
    }
    this.#disposed = true;
    this.#taskPorts.reset();
    this.#foreground?.dispose();
    this.#stopObserving?.();
    this.#stopObserving = undefined;
    this.#checkPathEcho?.();
    this.#accepting = undefined;
    this.#stopSuggestions?.();
    this.#clearGhost();
    this.#suggestCache = undefined;
    this.#stopConfig();
    this.#stopLink?.();
    this.#marks.dispose();
    this.#blocks.dispose();
    this.find.dispose();
    this.#stopZmodem?.();
    this.detach();
    clearTimeout(this.#ackRetry);
    this.#openEpoch += 1;
    this.#startupClipboard = [];
    this.#startupClipboardBytes = 0;
    this.#coalescedClipboard = 0;
    this.#clipboardSkipped = undefined;
    this.#openingAbort?.abort();
    this.#retireWebgl();
    this.#highlighter?.dispose();
    this.#watcher?.dispose();
    // A tab closed with a command running keeps what it printed so far.
    // Output left unread may hold its end: then it claims no full output.
    this.#recorder?.flush("dispose", this.#finalOutput === undefined && this.outputSettled);
    this.#recorder?.dispose();
    this.#clearPasteQueue();
    this.#clipboardBlocked = undefined;
    this.#input.close();
    this.#stopImeFix?.();
    this.#pin?.dispose();
    this.#output.close();
    for (const pending of this.#prompts.splice(0)) pending.resolve(CANCEL);
    if (this.#session) this.#zmodem?.dismiss(this.#session.id);
    const closing = (this.#session ?? this.#ended)?.close().catch(ignoreEndedSession);
    this.#ended = undefined;
    // Everything this terminal still owes the session limit: the close it
    // waited for before it opened, an open in flight that will be closed, and
    // its own session's close. A replacement waits for all of them, so a
    // chain of switches never reserves before the oldest permit is back.
    // A session it was made for and has yet to show ends with its tab as well.
    // One that only may still run does not: nobody was asked, and the next
    // page opens a tab for it.
    const adopt = this.mayStillRun ? undefined : this.#adopt;
    const ending =
      adopt === undefined
        ? undefined
        : Promise.resolve(this.#inflight).then(() =>
            this.#sessions.end?.(adopt).catch((error: unknown) => {
              if (this.#unsure) this.#leftRunning?.();
              ignoreEndedSession(error);
            }),
          );
    this.closed = Promise.all([this.#heldUntil, this.#inflight, closing, ending]).then(
      () => undefined,
    );
    this.#session = undefined;
    this.#settleOpened?.(undefined);
    this.terminal.dispose();
    this.#listeners.clear();
  }

  /** The session to send input to, waiting for one that is still opening. */
  async #withWritable(
    send: (session: TerminalSession) => Promise<void>,
    secret = false,
  ): Promise<void> {
    const epoch = this.#openEpoch;
    const screen = this.#screenEpoch;
    const grant = this.#desktopControl?.revision ?? 0;
    const session = this.#session ?? (this.#opening ? await this.#opened : undefined);
    if (
      session &&
      session === this.#session &&
      epoch === this.#openEpoch &&
      screen === this.#screenEpoch &&
      !this.#disposed &&
      !this.#screenLocked &&
      grant === (this.#desktopControl?.revision ?? 0)
    ) {
      await send(session);
    } else if (secret) {
      throw new Error("The terminal changed before the password was typed");
    }
  }

  #open(): void {
    const abort = new AbortController();
    this.#openingAbort = abort;
    // The screen it left makes way for the next session.
    void this.#ended?.close().catch(ignoreEndedSession);
    this.#ended = undefined;
    this.#attached = undefined;
    this.#lateMarks = undefined;
    this.#receivedEnd = 0;
    const release = () => {
      if (this.#openingAbort === abort) this.#openingAbort = undefined;
    };
    this.#startupClipboard = [];
    this.#startupClipboardBytes = 0;
    this.#coalescedClipboard = 0;
    this.#clipboardSkipped = undefined;
    this.#integratedShell = undefined;
    this.#directoryReportsAllowed = true;
    this.#firstDirectoryPrompt = true;
    this.#taskPorts.reset();
    this.#directoryStartInput = this.#typingRevision;
    this.#initialDirectoryHost = undefined;
    this.#nextDirectory = undefined;
    this.#promptDirectory = undefined;
    this.#shellFolder = undefined;
    const epoch = ++this.#openEpoch;
    this.#desktopControl = undefined;
    this.#watchSize = undefined;
    this.#lastPhysicalGrid = undefined;
    this.#checkpointUnavailable = false;
    this.#orderedGrid = false;
    this.#pendingGrids = 0;
    this.#screenGap = false;
    this.#answered = false;
    this.#checkpointPrefix = undefined;
    this.#screenReplay = undefined;
    this.#gridPending = [];
    this.#gridHead = 0;
    const current = () => epoch === this.#openEpoch && !this.#disposed;
    /** This session already ended, perhaps before `open` returned. */
    let ended = false;
    this.#opening = true;
    this.#opened = new Promise((settle) => {
      this.#settleOpened = settle;
    });
    this.#sentSize = { cols: this.terminal.cols, rows: this.terminal.rows };
    // The backend counts output per session, from its first byte, which
    // may be parsed before `open` returns; and numbers its commands so.
    this.#parsedBytes = 0;
    this.#outputCounter = new MarkCounter();
    this.agentReady = false;
    this.agentResponded = false;
    this.#awaitingAgentResponse = false;
    // The new session's first screen is its own to mark.
    this.#sessionWritten = 0;
    this.#sessionParsed = 0;
    this.#finalOutput = undefined;
    this.#exitAfterReplay = undefined;
    this.#awaySince = undefined;
    // A pane that took the place of another waits for that one's session to
    // close first, so the two never hold the session limit at once.
    const gate = this.#openGate;
    this.#openGate = undefined;
    const trial = this.#folderTrial;
    const checkFolder =
      trial || (this.#spec.kind === "local" && this.#spec.folder !== undefined)
        ? undefined
        : this.#checkRestoreFolder;
    const adopt = this.#adopt;
    this.#stopWaiting();
    this.#unshown = adopt !== undefined;
    this.#painted = false;
    /** A new session, not one that ran already. */
    let starts = adopt === undefined;
    const sessions: Pick<SessionClient, "open"> =
      gate || checkFolder || adopt !== undefined
        ? {
            open: async (...args) => {
              await gate;
              // Gone while it waited: nothing is opened, so nothing is left
              // to close for the pane that took this one's place.
              if (!current()) throw new Error("the pane was replaced before it opened");
              if (adopt !== undefined) {
                const running = await this.#attachTo(adopt, args[2]);
                if (running) return running;
                if (!current()) throw new Error("the pane was replaced before it opened");
                starts = true;
                // It was typed for this pane's shell, which is a new one.
                this.#unshown = false;
                this.#typeWaiting();
              }
              await checkFolder?.();
              if (!current()) throw new Error("the pane was replaced before it opened");
              return this.#sessions.open(...args);
            },
          }
        : this.#sessions;
    this.#inflight = sessions
      .open(this.#withAgentRequest(trial?.spec ?? this.spec), this.#sentSize, {
        signal: abort.signal,
        onPrompt: (prompt, withdrawn) =>
          current() ? this.#ask(prompt, withdrawn) : Promise.resolve(CANCEL),
        onScreenGap: () => {
          if (current() && !ended) this.#loseScreen();
        },
        onAnswered: () => {
          if (!current()) return;
          this.#answered = true;
          if (starts && this.#afterLoss) this.#beginBelow();
        },
        onAway: (away) => {
          if (current() && !ended) this.#receiveAway(away);
        },
        onAttached: (state) => {
          if (current()) this.#receiveAttached(state);
        },
        onScreenSnapshot: (size, contents, prefix, at, above) => {
          if (!current() || ended) return;
          if (at !== undefined) this.#receivedEnd = at;
          this.#receiveCheckpoint(size, contents, prefix, this.#receivedEnd, above);
        },
        onGrid: (size) => {
          if (!current() || ended) return;
          this.#lastPhysicalGrid = size;
          if (this.#screenGap) {
            this.#write(size);
            return;
          }
          if (++this.#pendingGrids > 256) {
            this.#loseScreen();
            return;
          }
          this.#orderedGrid = true;
          this.#write(size);
        },
        onControl: (local, revision, size) => {
          if (current() && !ended) this.#receiveControl(local, revision, size);
        },
        onOutput: (data, messageIndex, at) => {
          if (current()) {
            if (at !== undefined) {
              // Output was dropped before this: it was never this view's to parse.
              if (at > this.#receivedEnd && !this.#screenGap)
                this.#parsedBytes += at - this.#receivedEnd;
              this.#receivedEnd = at;
            }
            this.#receivedEnd += data.byteLength;
            if (import.meta.env.VITE_TAUMINUS_BENCH === "1" && data.byteLength)
              this.benchmarkOutput?.received(data, messageIndex);
            this.#write(data);
          }
        },
        onExit: (code, lost, outputBytes) => {
          if (ended || !current()) return;
          ended = true;
          this.#ended = this.#session;
          this.#session = undefined;
          this.#foreground?.reset();
          this.#clipboardSkipped = undefined;
          const finish = () => {
            this.#recorder?.flush(lost ? "disconnect" : "exit");
            if (
              lost &&
              (this.#savedLinkHost ||
                this.spec.kind === "telnet" ||
                (this.spec.kind === "plain-agent" && this.spec.hostId !== null))
            ) {
              this.#lost();
            } else {
              this.#afterLoss = false;
              // Lost on this computer: no process keeps it any more.
              const here =
                this.spec.kind === "local" ||
                (this.#spec.kind === "plain-agent" && this.#spec.hostId === null);
              if (
                (!lost || here) &&
                this.#spec.kind === "plain-agent" &&
                (this.#spec.hostId === null || code !== null)
              ) {
                this.#setSpec({ ...this.#spec, exited: true });
                this.#specChanged?.();
              }
              const showsLoss = lost && (here || this.spec.kind === "mosh");
              this.#setStatus({ kind: "exited", code, ...(showsLoss ? { lost: true } : {}) });
            }
          };
          const settle = () => {
            const finalBytes = outputBytes ?? this.#sessionWritten;
            if (
              this.#recorder &&
              (this.spec.kind === "local" ||
                this.spec.kind === "host" ||
                this.spec.kind === "telnet") &&
              this.#sessionParsed < finalBytes
            ) {
              // Separate IPC channels can deliver exit before the last batch.
              // Keep the recorder and its screen until xterm parses that batch.
              this.#finalOutput = { bytes: finalBytes, finish };
            } else finish();
          };
          // The modes to end and the screen to keep are the checkpoint's.
          if (this.#screenReplay) this.#exitAfterReplay = settle;
          else {
            this.#stopWaiting();
            settle();
          }
        },
      })
      .then(async (opened) => {
        release();
        if (!current()) {
          // Stopped or gone while connecting.
          // The pane that took this one's place waits for this close too.
          return opened.close().catch(ignoreEndedSession);
        }
        this.#opening = false;
        this.#adopt = undefined;
        if (this.#spec.kind === "plain-agent" && opened.agentKey) {
          const { label, hostId, hostLabel, exited, project, folder, taskCheckout } = this.#spec;
          const conversation = opened.conversation ?? this.#spec.conversation;
          this.#setSpec({
            kind: "plain-agent",
            label,
            hostId,
            hostLabel,
            key: opened.agentKey,
            ...(taskCheckout ? { taskCheckout } : {}),
            ...(project !== undefined ? { project } : {}),
            ...(folder !== undefined ? { folder } : {}),
            ...(conversation ? { conversation } : {}),
            ...(exited ? { exited } : {}),
          });
          this.#specChanged?.();
          if (ended) this.#notify();
        }
        if (ended) {
          this.#startupClipboard = [];
          this.#startupClipboardBytes = 0;
          this.#coalescedClipboard = 0;
          // The exit callback already handled this session.
          this.#ended = opened;
          this.#specChanged?.();
          this.#settleOpened?.(undefined);
          return undefined;
        }
        if (trial) this.#folderTrial = undefined;
        // The old session was found after all: it is in its own folder.
        if (trial && opened.id !== adopt) {
          this.#setSpec(trial.spec);
          trial.confirmed();
          this.#specChanged?.();
        }
        this.#session = opened;
        this.#replaced = undefined;
        this.#claim(opened);
        if (opened.id === adopt) {
          // It looks only after Enter, and an agent may run already.
          this.#poke();
        } else {
          // The workspace keeps the session's id, for the page after this one.
          this.#specChanged?.();
        }
        if (this.#screenGap && !this.#screenReplay) this.#requestScreen();
        if (OUTPUT_KINDS.has(this.#spec.kind)) {
          const size = this.#sentSize ?? { cols: this.terminal.cols, rows: this.terminal.rows };
          this.#watchOutputs?.(opened.id, size);
        }
        void this.#drainClipboard(opened.id);
        this.#settleOpened?.(opened);
        this.#watchLink();
        if (this.#afterLoss) {
          // One that is kept said so before its prompt came, as did a new
          // shell on this computer.
          if (this.#spec.kind !== "local" && !this.#answered)
            this.terminal.write("\u001b[2m[connected again]\u001b[0m\r\n");
          this.#afterLoss = false;
        }
        this.#setStatus(this.#runningStatus());
        if (this.#unshown && this.#painted && !this.#screenGap) {
          this.#unshown = false;
          this.#typeWaiting();
        }
        this.#flushAcknowledgements();
        // The grid may have changed while the session was opening.
        this.#resizeSession();
        return undefined;
      })
      .catch((error: unknown) => {
        release();
        if (!current()) return undefined;
        this.#opening = false;
        this.#stopWaiting();
        this.#startupClipboard = [];
        this.#startupClipboardBytes = 0;
        this.#coalescedClipboard = 0;
        this.#settleOpened?.(undefined);
        // Questions the connect left unanswered no longer matter.
        for (const pending of this.#prompts.splice(0)) pending.resolve(CANCEL);
        if (error instanceof AgentGone && this.#spec.kind === "plain-agent") {
          this.#setSpec({ ...this.#spec, exited: true });
          this.#specChanged?.();
          this.#setStatus({ kind: "exited", code: null, lost: true });
          return undefined;
        }
        const code = error instanceof SessionCommandError ? error.code : undefined;
        const errorClass = error instanceof SessionCommandError ? error.errorClass : undefined;
        const message = errorMessage(error);
        // No new shell came: the pane can still look for the one before.
        this.#adopt ??= this.#replaced;
        this.#replaced = undefined;
        this.#setStatus({
          kind: "failed",
          message,
          code,
          ...(errorClass ? { errorClass } : {}),
          ...(error instanceof RestoreFolderError || code === "folder_unavailable"
            ? { projectFolder: true }
            : {}),
          ...(this.#afterLoss ? { afterLoss: true } : {}),
          // A new agent after a lost one failed: the person may start
          // another, with a new request, when they choose.
          ...(this.#afterLoss && this.#spec.kind === "plain-agent" && this.#agentRequest
            ? { agentLost: true }
            : {}),
        });
        return undefined;
      });
  }

  /**
   * Shows the running session `id`, or answers `undefined` once the backend
   * says there is none. Any other failure keeps the id: a retry asks for it
   * again, and never starts a second process in its place.
   */
  async #attachTo(id: string, events: SessionEvents): Promise<TerminalSession | undefined> {
    this.#unsure = false;
    try {
      if (this.#sessions.attach)
        return await this.#sessions.attach(id, events, sessionKind(this.#spec));
    } catch (error) {
      if (!(error instanceof SessionCommandError && error.code === "not_found")) {
        this.#unsure = true;
        throw error;
      }
    }
    if (this.#adopt === id) this.#adopt = undefined;
    // Nothing starts an agent again but the person, and not from here.
    if (this.#spec.kind === "plain-agent" && !this.#agentRequest) throw new AgentGone();
    return undefined;
  }

  /**
   * Shows the session this terminal was made for without waiting for a view:
   * its size is known, and its title, its state and its rules matter in a
   * tab that is not on screen too.
   */
  adopt(): void {
    if (this.#disposed || this.#started || this.#adopt === undefined) return;
    this.#started = true;
    this.#open();
  }

  /** A session that goes on, as its host can be reached or not. */
  #runningStatus(): TerminalStatus {
    return this.#awaySince === undefined
      ? { kind: "running" }
      : { kind: "away", since: this.#awaySince, link: this.#link, error: this.#linkError };
  }

  /**
   * Moves what the lost session showed into the scrollback, before the first
   * output of the new one. Its holder answers where the cursor is, and counts
   * the rows from an empty screen.
   */
  #beginBelow(): void {
    const said = this.#spec.kind === "local" ? "" : "\u001b[2m[connected again]\u001b[0m\r\n";
    // From row n, this many line feeds scroll the n rows above it away.
    const feeds = "\n".repeat(this.terminal.rows - 1);
    this.terminal.write(`${said}${feeds}\u001b[H\u001b[J`);
  }

  /** Nothing of the session ends: it stands still until its host is back. */
  #receiveAway(away: boolean): void {
    this.#awaySince = away ? (this.#awaySince ?? Date.now()) : undefined;
    if (away) this.#watchLink();
    // While it opens, the open reply sets the status.
    if (this.#status.kind === "running" || this.#status.kind === "away")
      this.#setStatus(this.#runningStatus());
  }

  /** Keep the screen and close terminal modes and pending work from the old stream. */
  #lost(): void {
    const what = this.#answered ? "session" : "connection";
    this.terminal.write(`${plainModes(this.terminal)}\r\n\u001b[2m[${what} lost]\u001b[0m\r\n`);
    this.#clearPasteQueue();
    this.#clipboardBlocked = undefined;
    this.#closeCompletion();
    this.#input.clear();
    const now = Date.now();
    if (this.#savedLinkHost) {
      this.#watchLink();
      this.#setStatus({
        kind: "cached",
        since: now,
        link: this.#link,
        error: this.#linkError,
        ...(this.#answered ? { kept: true as const } : {}),
      });
      return;
    }
    if (this.#spec.kind === "plain-agent" && !this.#agentRequest) {
      // Shown again after a reload: its request went with the page before,
      // so there is no new agent to start from it, only a conversation.
      this.#afterLoss = false;
      this.#setStatus({ kind: "exited", code: null, lost: true });
      return;
    }
    this.#afterLoss = true;
    if (this.#spec.kind === "plain-agent") {
      this.#setStatus({
        kind: "failed",
        message: this.#answered
          ? `The agent's session can no longer be found on ${this.#spec.hostLabel}.`
          : `The connection to ${this.#spec.hostLabel} was lost. The agent may still be running there; Tauminus cannot confirm that it ended.`,
        code: "connect_failed",
        afterLoss: true,
        agentLost: true,
      });
      return;
    }
    this.#setStatus({
      kind: "failed",
      message: "The connection was lost.",
      code: "connect_failed",
      afterLoss: true,
    });
  }

  /**
   * Takes a plain agent's one-shot request for this open and keeps it for
   * [`startNewAgent`]. A spec whose request was taken opens nothing new.
   */
  #withAgentRequest(spec: SessionSpec): SessionSpec {
    if (spec.kind !== "plain-agent") return spec;
    const request = spec.takeRequest?.();
    if (!request) return spec;
    // Starting a new agent after link loss must not replay a previous resume.
    this.#agentRequest = spec.conversation ? { ...request, args: [] } : request;
    return { ...spec, takeRequest: once(request) };
  }

  /** Whether this pane took a plain-agent launch request of its own. */
  get hasPlainAgentRequest(): boolean {
    return this.#agentRequest !== undefined;
  }

  /**
   * Starts a new agent from the same request after the connection to the
   * last one was lost. The person asks for it: the earlier process may
   * still run, and nothing replays the request on its own. Each call hands
   * the open one new request; a failed attempt leaves this action offered.
   */
  startNewAgent(): void {
    const request = this.#agentRequest;
    if (
      this.#disposed ||
      this.#opening ||
      this.#spec.kind !== "plain-agent" ||
      this.#status.kind !== "failed" ||
      this.#status.agentLost !== true ||
      !request
    )
      return;
    this.#setSpec({
      kind: "plain-agent",
      label: this.#spec.label,
      hostId: this.#spec.hostId,
      hostLabel: this.#spec.hostLabel,
      ...(this.#spec.project === undefined ? {} : { project: this.#spec.project }),
      ...(this.#spec.folder === undefined ? {} : { folder: this.#spec.folder }),
      ...(request.taskCheckout ? { taskCheckout: request.taskCheckout } : {}),
      takeRequest: once(request),
    });
    this.#reopen();
  }

  /** Output is whatever a remote program printed: open only what passes. */
  #activateLink(event: MouseEvent, url: string): void {
    if (asksToOpen(event, this.#mac) && isOpenableLink(url)) this.#openLink?.(url);
  }

  #ask(prompt: PromptKind, withdrawn?: AbortSignal): Promise<AnswerSpec> {
    if (this.#disposed || withdrawn?.aborted) return Promise.resolve(CANCEL);
    return new Promise((resolve) => {
      const pending = { prompt, resolve };
      this.#prompts.push(pending);
      // The backend no longer asks it, as when a security key answered.
      withdrawn?.addEventListener(
        "abort",
        () => {
          const at = this.#prompts.indexOf(pending);
          if (at < 0) return;
          this.#prompts.splice(at, 1);
          resolve(CANCEL);
          // Nothing waits on the user now: the tab shows what it showed
          // before this question raised it.
          if (this.#prompts.length === 0 && this.#activity === "waiting") {
            this.#activity = before;
          }
          this.#notify();
        },
        { once: true },
      );
      // A connect waiting on a password or a host key waits on the user.
      const before = this.#activity;
      this.#mark("waiting");
      this.#notify();
    });
  }

  #ackDiscarded(bytes: number): void {
    const ready = this.#acks.add(bytes);
    if (ready > 0) this.#acknowledge(ready);
    // The exit report counts every byte sent, including those a screen gap
    // discards. Count them as written and parsed so the exit does not wait.
    this.#sessionWritten += bytes;
    this.#sessionParsed += bytes;
    if (this.#finalOutput && this.#sessionParsed >= this.#finalOutput.bytes) {
      const { finish } = this.#finalOutput;
      this.#finalOutput = undefined;
      finish();
    }
  }

  #write(frame: Uint8Array | GridSize): void {
    if (this.#disposed) return;
    if (this.#screenGap) {
      const replay = this.#screenReplay;
      if (replay) {
        replay.following.push(frame);
        if (frame instanceof Uint8Array) replay.bytes += frame.byteLength;
        if (replay.following.length > 512 || replay.bytes > 512 * 1024) {
          this.#screenReplay = undefined;
          if (this.#adding) {
            // Output is missing now.
            this.#stopInput();
            this.#notify();
          }
          this.#ackDiscarded(replay.bytes);
          this.#requestScreen();
          this.#settleExit();
        }
      } else if (frame instanceof Uint8Array) this.#ackDiscarded(frame.byteLength);
      return;
    }
    if (this.#gridPending.length || (!(frame instanceof Uint8Array) && this.#outputEpochs.length)) {
      this.#gridPending.push(frame);
      return;
    }
    this.#display(frame);
  }

  #drainDisplay(): void {
    while (this.#gridHead < this.#gridPending.length) {
      const frame = this.#gridPending[this.#gridHead]!;
      if (!(frame instanceof Uint8Array) && this.#outputEpochs.length) break;
      this.#gridHead++;
      this.#display(frame);
    }
    if (this.#gridHead === this.#gridPending.length) {
      this.#gridPending = [];
      this.#gridHead = 0;
    } else if (this.#gridHead * 2 >= this.#gridPending.length) {
      this.#gridPending = this.#gridPending.slice(this.#gridHead);
      this.#gridHead = 0;
    }
  }

  #display(data: Uint8Array | GridSize): void {
    if (!(data instanceof Uint8Array)) {
      this.#pendingGrids--;
      this.#watchSize = data;
      this.terminal.resize(data.cols, data.rows);
      return;
    }
    if (this.#awaitingAgentResponse) {
      this.agentResponded = true;
      this.#awaitingAgentResponse = false;
    }
    this.#sessionWritten += data.byteLength;
    this.#lastInteractionAt = Date.now();
    this.#mark("unread");
    this.#pin?.output(data.byteLength);
    if (data.byteLength > 0) {
      for (const queue of [this.#submissionEpochs, this.#outputEpochs]) {
        const last = queue.at(-1);
        if (last?.epoch === this.#openEpoch) last.bytes += data.byteLength;
        else queue.push({ epoch: this.#openEpoch, bytes: data.byteLength });
      }
      this.#output.push(data);
    }
  }

  #acknowledge(bytes: number): void {
    this.#unacknowledged += bytes;
    this.#flushAcknowledgements();
  }

  /** Sends everything unacknowledged, with at most one ack call in flight. */
  #flushAcknowledgements(): void {
    const session = this.#session;
    if (!session || this.#ackInFlight || this.#unacknowledged === 0 || this.#disposed) {
      return;
    }
    const bytes = this.#unacknowledged;
    this.#unacknowledged = 0;
    this.#ackInFlight = true;
    session.acknowledge(bytes).then(
      () => {
        this.#ackInFlight = false;
        this.#flushAcknowledgements();
      },
      (error: unknown) => {
        this.#ackInFlight = false;
        if (isEndedSession(error)) {
          return;
        }
        console.error("acknowledgement failed; retrying", error);
        this.#unacknowledged += bytes;
        clearTimeout(this.#ackRetry);
        this.#ackRetry = setTimeout(() => this.#flushAcknowledgements(), ACK_RETRY_MS);
      },
    );
  }

  /** Takes a WebGL slot from the shared budget, loading the addon on first use. */
  #acquireWebgl(): void {
    if (this.#webglRetired) {
      return;
    }
    if (this.#webgl) {
      webglBudget.acquire(this, () => this.#retireWebgl());
      return;
    }
    if (this.#webglLoading) {
      return;
    }
    // Loaded on demand: webviews that use the DOM renderer never fetch or
    // parse the addon.
    this.#webglLoading = true;
    import("@xterm/addon-webgl")
      .then(({ WebglAddon }) => {
        this.#webglLoading = false;
        if (this.#disposed || this.#webglRetired || this.#webgl) {
          return;
        }
        this.#webgl = this.#loadWebgl(WebglAddon);
        if (this.#webgl) {
          webglBudget.acquire(this, () => this.#retireWebgl());
        }
      })
      .catch((error: unknown) => {
        this.#webglLoading = false;
        this.#webglRetired = true;
        console.warn("WebGL renderer unavailable; using the DOM renderer", error);
      })
      .finally(() => {
        // The size was not told while the renderer, and its cells, could change.
        if (this.#disposed || !this.#host) return;
        this.#fitGrid();
        this.#resizeSession();
      });
  }

  #loadWebgl(Addon: typeof WebglAddon): WebglAddon | undefined {
    try {
      if (this.#checkWindowsAdapter && isWindowsBasicRenderDriver(windowsAdapterName())) {
        this.#webglRetired = true;
        return undefined;
      }
      const webgl = new Addon();
      webgl.onContextLoss(() => this.#retireWebgl());
      this.terminal.loadAddon(webgl);
      if (
        this.#checkWindowsAdapter &&
        isWindowsBasicRenderDriver(windowsAdapterName(this.terminal.element))
      ) {
        this.#webglRetired = true;
        webgl.dispose();
        return undefined;
      }
      return webgl;
    } catch {
      // No WebGL2 context: xterm.js keeps the DOM renderer.
      this.#webglRetired = true;
      return undefined;
    }
  }

  /** Moves this terminal to the DOM renderer for good. Idempotent. */
  #retireWebgl(): void {
    webglBudget.release(this);
    this.#webglRetired = true;
    const webgl = this.#webgl;
    this.#webgl = undefined;
    if (!webgl) return;
    webgl.dispose();
    if (this.#disposed || !this.#host) return;
    // Its cells had another width: the last columns would be out of sight.
    this.#fitGrid();
    this.#resizeSession();
  }

  /** Resize events arrive in bursts while a window is dragged; apply one per frame. */
  #fitGrid(proposed = this.#fit.proposeDimensions()): void {
    // A shared PTY resizes its screen at the writer's ordered acknowledgement.
    if (this.#orderedGrid && (this.#session || this.#opening)) return;
    if (this.#desktopControl?.local === false) {
      if (this.#watchSize) this.terminal.resize(this.#watchSize.cols, this.#watchSize.rows);
    } else if (
      proposed &&
      Number.isFinite(proposed.cols) &&
      Number.isFinite(proposed.rows) &&
      (proposed.cols !== this.terminal.cols || proposed.rows !== this.terminal.rows)
    ) {
      // FitAddon.fit clears every painted row before xterm schedules the next frame.
      // Resize the measured grid directly so the old frame stays visible until repaint.
      this.terminal.resize(proposed.cols, proposed.rows);
    }
  }

  #scheduleFit(): void {
    cancelAnimationFrame(this.#frame);
    this.#frame = requestAnimationFrame(() => {
      const proposed = this.#fit.proposeDimensions();
      if (!proposed) return;
      if (proposed.cols !== this.terminal.cols || proposed.rows !== this.terminal.rows) {
        this.#fitGrid(proposed);
      }
      this.#resizeSession(proposed);
    });
  }

  /** Tells the session the grid size, once per change. */
  #resizeSession(proposed?: GridSize): void {
    // The cells of the renderer that is on its way have another width. A program
    // that is told both sizes draws twice, and some clear what was above.
    if (this.#screenGap || this.#webglLoading) return;
    const session = this.#session;
    const { cols, rows } =
      this.#orderedGrid && this.#host
        ? (proposed ?? this.#fit.proposeDimensions() ?? this.terminal)
        : this.terminal;
    // A pane that is not shown has none.
    if (!Number.isFinite(cols) || !Number.isFinite(rows)) return;
    if (
      !session ||
      this.#desktopControl?.local === false ||
      (this.#sentSize?.cols === cols && this.#sentSize.rows === rows)
    )
      return;
    this.#sentSize = { cols, rows };
    session.resize({ cols, rows }).catch(ignoreEndedSession);
  }

  #setStatus(status: TerminalStatus): void {
    this.#status = status;
    // A session that opens again, as Start new agent does, is awake.
    if (status.kind === "starting" || status.kind === "running") this.#sleeping = false;
    if (status.kind !== "running") {
      this.#accepting = undefined;
      this.#clearGhost();
      this.#suggestCache = undefined;
    }
    this.terminal.options.disableStdin = this.#screenLocked;
    // A recording ends with the session it records.
    if (status.kind !== "running" && status.kind !== "away") this.#recording = undefined;
    if (status.kind !== "running") {
      this.#fill = undefined;
      this.#offered = undefined;
      clearTimeout(this.#offerTimer);
    }
    if (status.kind === "failed" || (status.kind === "exited" && status.code !== 0)) {
      this.#mark("error");
    }
    this.#notify();
  }

  #notify(): void {
    for (const listener of this.#listeners) {
      listener();
    }
  }
}

/** The session of an agent is known to be gone, and its pane starts no other. */
class AgentGone extends Error {}

/**
 * A shell mark names a cell. xterm tracks the first row of a wrapped
 * line through reflow, but the row containing the mark can disappear.
 * Keep both that distance in cells and a marker on the cell's current
 * row. The latter survives when only the start of a prompt is trimmed.
 */
function markBlockCell(
  term: Terminal,
  edge: "start" | "end",
  { row, col: x }: { row: number; col: number },
): LineMarker | undefined {
  const buffer = term.buffer.active;
  const bottom = buffer.baseY + buffer.cursorY;
  const initial = term.registerMarker(row - bottom);
  if (!initial || (x === 0 && !buffer.getLine(row)?.isWrapped)) return initial;
  // A wide glyph can leave the final cell unused when it wraps.
  const width = (at: number) => {
    const last = buffer.getLine(at)?.getCell(term.cols - 1);
    return last?.getWidth() === 1 &&
      !last.getChars() &&
      buffer
        .getLine(at + 1)
        ?.getCell(0)
        ?.getWidth() === 2
      ? term.cols - 1
      : term.cols;
  };
  let first = row;
  let offset = x;
  while (first > 0 && buffer.getLine(first)?.isWrapped) {
    first -= 1;
    offset += width(first);
  }
  const start = first === row ? initial : term.registerMarker(first - bottom);
  if (!start) return initial;
  let origin = start;
  let physical = initial;
  let cols = term.cols;
  let column = x;
  const offsetFrom = (from: number) => {
    let cells = column;
    for (let at = from; at < physical.line; at++) cells += width(at);
    return cells;
  };
  const containsCursor = (cursor: number) => {
    if (cursor < origin.line) return false;
    for (let at = origin.line + 1; at <= cursor; at++) {
      if (!buffer.getLine(at)?.isWrapped) return false;
    }
    return true;
  };
  // Narrowing can insert rows and trim the start of this line in the same
  // resize. Even the marker on the old physical row can go while its text
  // survives. The next hard line break follows that text through both changes.
  const cellsUntil = (from: number, after: number): number | undefined => {
    if (from >= after || buffer.getLine(after)?.isWrapped) return undefined;
    let cells = 0;
    for (let at = from; at < after - 1; at++) {
      if (!buffer.getLine(at + 1)?.isWrapped) return undefined;
      cells += width(at);
    }
    const last = buffer.getLine(after - 1);
    const cell = buffer.getNullCell();
    for (let i = term.cols - 1; i >= 0; i--) {
      if (last?.getCell(i, cell)?.getChars()) return cells + i + cell.getWidth();
    }
    return cells;
  };
  let tail: { after: IMarker; cells: number } | undefined;
  // At OSC 133 B the next glyph may still wrap, including a wide glyph
  // with one cell left. Soft wraps don't emit a line feed. Resolve the
  // cell on the write that prints it, before a resize clips the prefix.
  const followWrap = () => {
    if (!pending || term.buffer.active.type !== "normal") return;
    pending.dispose();
    pending = undefined;
    if (
      !physical.isDisposed &&
      column >= cols - 1 &&
      buffer.getLine(physical.line + 1)?.isWrapped &&
      column >= width(physical.line)
    ) {
      const wrapped = term.registerMarker(physical.line + 1 - (buffer.baseY + buffer.cursorY));
      if (wrapped) {
        if (physical !== origin) physical.dispose();
        physical = wrapped;
        column = 0;
      }
    }
  };
  // At D the last output cell is already printed. Its exclusive end can
  // equal the new width even when xterm clips the cursor one cell back.
  let pending: IDisposable | undefined;
  if (edge === "start") {
    pending = term.onWriteParsed(() => {
      if (physical.line !== buffer.baseY + buffer.cursorY || column !== buffer.cursorX)
        followWrap();
    });
  }
  const endsAt = (next: number) => {
    const cells = cellsUntil(physical.line, next);
    if (cells === undefined || cells < column) return;
    const after = term.registerMarker(next - (buffer.baseY + buffer.cursorY));
    if (after) tail = { after, cells: cells - column };
  };
  const feed = term.onLineFeed(() => {
    if (term.buffer.active.type !== "normal") return;
    feed.dispose();
    // A hard break in the same write arrives before onWriteParsed.
    followWrap();
    if (!physical.isDisposed) endsAt(buffer.baseY + buffer.cursorY);
  });
  // A mark on a line above the cursor's, from a checkpoint: its line has
  // ended, and the next line feed ends another.
  let below = row + 1;
  while (below <= bottom && buffer.getLine(below)?.isWrapped) below += 1;
  if (below <= bottom) {
    feed.dispose();
    endsAt(below);
  }
  const reflow = () => {
    if (origin.isDisposed) {
      if (cols !== term.cols && tail) {
        // Only the top logical line can have lost a prefix. Count back
        // from its end, excluding the unused cells before wide glyphs.
        const cells = cellsUntil(0, tail.after.line);
        if (cells === undefined || cells < tail.cells) {
          physical.dispose();
          return;
        }
        offset = cells - tail.cells;
      } else {
        if (physical.isDisposed) return;
        offset = offsetFrom(0);
      }
      // Row zero is now the start of the surviving fragment. Mark it
      // before a wider reflow can merge away the physical row.
      const remaining =
        physical.line === 0 ? physical : term.registerMarker(-(buffer.baseY + buffer.cursorY));
      if (!remaining) return;
      origin = remaining;
    }
    if (cols === term.cols) return;
    const cursor = buffer.baseY + buffer.cursorY;
    cols = term.cols;
    // Before the first glyph, xterm clips the insertion point to the
    // last cell. A narrow glyph fits there and a wide one still wraps.
    if (pending && physical.line === cursor && column >= cols) {
      column = buffer.cursorX;
      offset = offsetFrom(origin.line);
      return;
    }
    // xterm clips the cursor's logical line in place. A wrapped command
    // keeps its physical cell, but the prefix can lose cells before Enter.
    if (!physical.isDisposed && physical !== origin && containsCursor(cursor)) {
      offset = offsetFrom(origin.line);
      return;
    }
    let line = origin.line;
    column = offset;
    while (column >= cols - 1 && buffer.getLine(line + 1)?.isWrapped) {
      const cells = width(line);
      if (column < cells) break;
      column -= cells;
      line += 1;
    }
    if (physical.line !== line) {
      const next = line === origin.line ? origin : term.registerMarker(line - cursor);
      if (!next) return;
      if (physical !== origin) physical.dispose();
      physical = next;
    }
  };
  return {
    reflow,
    get line() {
      return physical.line;
    },
    get column() {
      return column;
    },
    get isDisposed() {
      return origin.isDisposed && physical.isDisposed;
    },
    dispose() {
      feed.dispose();
      pending?.dispose();
      tail?.after.dispose();
      origin.dispose();
      if (origin !== physical) physical.dispose();
    },
  };
}

const HEX_COLOUR = /^#[0-9a-f]{6}$/iu;

/** The find's colours from the pane's tokens; `undefined` while it has none to read. */
function findColours(element: HTMLElement | undefined): FindColours | undefined {
  if (!element) return undefined;
  const style = getComputedStyle(element);
  const read = (name: string) => {
    const value = style.getPropertyValue(name).trim();
    return HEX_COLOUR.test(value) ? value : undefined;
  };
  const match = read("--terminal-find-match");
  const active = read("--terminal-find-active");
  const text = read("--terminal-foreground");
  return match && active && text ? { match, active, text } : undefined;
}

/** The terminal colours the page's tokens set, as `element` inherits them. */
export function themeFrom(element: HTMLElement): ITheme {
  const style = getComputedStyle(element);
  const read = (name: string) => style.getPropertyValue(name).trim() || undefined;
  const theme: ITheme = {};
  const background = read("--terminal-background");
  const foreground = read("--terminal-foreground");
  const cursor = read("--terminal-cursor");
  const selection = read("--terminal-selection");
  if (background) theme.background = background;
  if (foreground) theme.foreground = foreground;
  if (cursor) theme.cursor = cursor;
  if (selection) theme.selectionBackground = selection;
  for (const key of ANSI_KEYS) {
    const color = read(`--terminal-${key.replace(/[A-Z]/gu, (c) => `-${c.toLowerCase()}`)}`);
    if (color) theme[key] = color;
  }
  return theme;
}

/** The same colours for a program that asks for them. */
export function looksFrom(element: HTMLElement): TerminalLooks {
  const theme = themeFrom(element);
  return {
    foreground: theme.foreground ?? null,
    background: theme.background ?? null,
    cursor: theme.cursor ?? null,
    palette: ANSI_KEYS.map((key) => theme[key] ?? ""),
  };
}

/** The 16 ANSI colors, each read from --terminal-<name> (brightRed is --terminal-bright-red). */
const ANSI_KEYS = [
  "black",
  "red",
  "green",
  "yellow",
  "blue",
  "magenta",
  "cyan",
  "white",
  "brightBlack",
  "brightRed",
  "brightGreen",
  "brightYellow",
  "brightBlue",
  "brightMagenta",
  "brightCyan",
  "brightWhite",
] as const satisfies readonly (keyof ITheme)[];

/**
 * Writes and acknowledgements race with session exit, so `not_found` is
 * expected and ignored. Anything else is a bug worth seeing in the console.
 */
function ignoreEndedSession(error: unknown): void {
  if (isEndedSession(error)) {
    return;
  }
  console.error("terminal session command failed", error);
}

function isEndedSession(error: unknown): boolean {
  return error instanceof SessionCommandError && error.code === "not_found";
}

/** Strips C0 and C1 control characters and caps the length; titles come from untrusted output. O(n). */
function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
