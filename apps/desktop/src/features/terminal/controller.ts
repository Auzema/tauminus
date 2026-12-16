// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ChatReceiver } from "@/ipc/agent-chat.ts";
import { type PaneAttention, ACTIVITY_RANK } from "./activity.ts";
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
import { connectionOf } from "@/features/hosts/host-status.ts";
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
  type SessionSpec,
  type SettingView,
  type TerminalSession,
  type RuntimeAttached,
  type RuntimeEvents,
} from "@/ipc/index.ts";

import { ACK_THRESHOLD_BYTES, AckBatcher } from "./ack-batcher.ts";
import {
  type ConfigFeed,
  type TerminalConfig,
  fixedFeed,
  planConfig,
  startOptions,
  takeConfig,
} from "./config.ts";
import { atSecretPrompt, isPasswordPrompt } from "./screen-line.ts";
import type { AutomaticAdmission } from "./auto-input.ts";
import { CommandRecorder, type RecordedCommand } from "./recorder.ts";
import type { ZmodemHub, ZmodemState } from "./zmodem.ts";
import { TaskPortDiagnostics, type TaskPortChecker } from "./task-port-diagnostic.ts";
import { sanitizeTitle } from "./title.ts";
import { ForegroundWatch } from "./foreground.ts";
import {
  BlockTracker,
  type CommandBlock,
  type LineMarker,
  lastLine,
  placeOf,
  runTime,
} from "./command-blocks.ts";
import { escapeTerm } from "./find.ts";
import { type FindColours, TerminalFind } from "./find-session.ts";

import { MarkCounter, ShellMarks } from "./shell-marks.ts";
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
import { optimizeWebKitScrollback } from "./webkit-scrollback.ts";
import { type HighlightSource, Highlighter } from "./highlighter.ts";

/** What xterm.js sends back for a program's query (DA, DSR, OSC colours, DECRQM). */
const TERMINAL_REPLY =
  // oxlint-disable-next-line no-control-regex -- terminal replies are control sequences
  /^(?:\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)|\u001bP[^\u001b]*\u001b\\|\u001b\[\??\d+;\d+R|\u001b\[[?>]?[\d;]*c|\u001b\[\??\d+;\d+\$y|\u001b\[0n)$/u;

// The plain agent's native input recorder recognizes these four xterm queries.
// oxlint-disable no-control-regex -- xterm device attributes and cursor reports
const AGENT_QUERIES = [
  { id: { final: "c" }, param: 0, reply: /^\x1b\[\?1;2c$/u },
  { id: { prefix: ">", final: "c" }, param: 0, reply: /^\x1b\[>0;276;0c$/u },
  { id: { final: "n" }, param: 6, reply: /^\x1b\[\d+;\d+R$/u },
  { id: { prefix: "?", final: "n" }, param: 6, reply: /^\x1b\[\?\d+;\d+R$/u },
] as const;
// oxlint-enable no-control-regex

/**
 * How many cursor position queries `data` holds, as `ESC [ 6 n` or
 * `ESC [ ? 6 n`, ending in its last 4 bytes or later. O(n).
 */
function cursorQueries(data: Uint8Array): number {
  let count = 0;
  for (let i = 0; i + 3 < data.length; i += 1) {
    if (data[i] !== 0x1b || data[i + 1] !== 0x5b) continue;
    const at = data[i + 2] === 0x3f ? i + 3 : i + 2;
    if (data[at] === 0x36 && data[at + 1] === 0x6e) count += 1;
  }
  return count;
}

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
/**
 * How long a marked attach over a cached screen waits for its first
 * screen's mark, in ms. tmux writes none to a client whose
 * terminal-overrides take `Sync` away; past this, the pane asks tmux to
 * draw the screen again and mark it (`checkScreen`). A client that cannot
 * be asked stays read only, and the bar says the mark may never come.
 */
const MARK_WAIT_MS = 2000;
/**
 * The first wait for a screen check's mark before asking again, in ms. It
 * doubles on each attempt up to `CHECK_MAX_MS`: a mark lost to a slow
 * terminal is asked for again with a longer message time on the host.
 */
const CHECK_RETRY_MS = 1500;
const CHECK_MAX_MS = 12_000;
export type TerminalStatus =
  | { kind: "starting" }
  | { kind: "running" }
  | { kind: "cached"; since: number; link: LinkView | undefined; error: string | undefined }
  | { kind: "exited"; code: number | null; lost?: true }
  | {
      kind: "failed";
      message: string;
      code: ErrorCode | undefined;
      /** For a failed connect, its class of spec 4.3 as the backend named it. */
      errorClass?: ErrorClassView;
      /** The screen holds the lost session's work. */
      afterLoss?: boolean;
      /**
       * A Herdr session waiting for the person: nothing was attached and no
       * Herdr command ran. Rescan or Start core is theirs to choose.
       */
      waiting?: true;
      projectFolder?: true;
      /**
       * A saved-host agent whose SSH connection dropped: its process may
       * still run, unverified. Only the person starts a new one.
       */
      agentLost?: true;
    };

/**
 * A reattach over a cached screen, as the Cached bar shows it: `offered`
 * (a client that marks no first screen and cannot be asked to: Show live
 * session), `marking` (the live screen of a marked attach, waiting for
 * its mark), `checking` (tmux was asked to draw the screen again and mark
 * it: input opens on that mark), `unmarked` (the live screen of a client
 * that marks no first screen and cannot be asked to, or whose mark is
 * overdue: read only, since nothing verifies that its screen is complete).
 */
export type LiveSessionStep = "offered" | "marking" | "checking" | "unmarked";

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

/** Observe each rendered run before the next parser operation can edit it.
 * xterm 6 exposes only a batch-level onWriteParsed. Its buffer service
 * also reports wraps that WebKit viewport sync coalesces. */
function observeHistory(terminal: Terminal, recorder: CommandRecorder, scroll: () => void): void {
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
  readonly sessionId: number;
  readonly hostId: string | null;
  readonly access: ClipboardAccess;
  readonly count: number;
}

type Listener = () => void;

/** 32 lowercase hex digits from the browser's random source. */
function creationToken(): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
}

/** Attachment is synchronous, but choosing the saved window may require a layout check. */
export interface TerminalRuntimeEvents extends RuntimeEvents {
  readonly restoringFocus?: Promise<void> | undefined;
}

/** A session of a Herdr core, which attaches only after the person's Rescan. */
function isHerdr(spec: SessionSpec): boolean {
  return spec.kind === "runtime" && spec.key.instance.startsWith("herdr:");
}

/** The session name and space of a Herdr terminal, as a scan read them. */
interface HerdrOrigin {
  readonly session: string;
  readonly space?: string;
}

/** `spec` marked with `origin`: its session and its space, or none. */
function withOrigin<T extends { session?: string; space?: string }>(
  spec: T,
  origin: HerdrOrigin,
): T {
  const next = { ...spec, session: origin.session };
  delete next.space;
  return origin.space === undefined ? next : { ...next, space: origin.space };
}

/** A link on which a session can attach: SSH is up, with or without the host state. */
function linkIsUp(link: LinkView | undefined): boolean {
  return connectionOf(link)?.kind === "connected";
}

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
    | { session: number; agent: string; revision: string; status: "pending" | "accepted" }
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
  /** What the session opens: the runtime spec of a created session once it is attached. */
  #spec: SessionSpec;
  readonly #sessions: SessionClient;
  readonly #hostLinks: HostLinkClient | undefined;
  readonly #savedLinkHost: string | undefined;
  readonly openFresh: (() => void) | undefined;
  readonly restoredLocal: boolean;
  readonly chooseFolder: (() => void) | undefined;
  readonly changeSavedFolder: ((path: string) => string | undefined) | undefined;
  readonly #checkRestoreFolder: (() => Promise<void>) | undefined;
  /** Returns the action to confirm when resuming would discard an unsent draft. */
  readonly resumeConversation: (() => void | (() => void)) | undefined;
  readonly #hasChatDraft: (() => boolean) | undefined;
  /** Starts a new session after the key this pane held stopped answering. */
  readonly newSession: (() => void) | undefined;
  /** Reads the host's sessions again: what an unconfirmed request did. */
  readonly rescan: (() => void) | undefined;
  /** Start core on the host of a waiting Herdr session (ADR 0044). */
  readonly startHerdr: (() => Promise<void>) | undefined;
  readonly #reattach: (() => void) | undefined;
  readonly #retryByKey: (() => boolean) | undefined;
  readonly #mayReattach: (() => boolean) | undefined;
  readonly #specChanged: (() => void) | undefined;
  readonly #specListeners = new Set<Listener>();
  /** Settles once this terminal's session is closed; at once when it had none. */
  closed: Promise<void> = Promise.resolve();
  #openGate: Promise<unknown> | undefined;
  /** The close this terminal waited for before it opened, whether it has opened or not. */
  #heldUntil: Promise<unknown> | undefined;
  /** The open in flight, settled once it ended and, if it was stale, was closed. */
  #inflight: Promise<unknown> | undefined;
  /**
   * The link was seen down since this pane attached, or the user asked for
   * a reconnect. Kept whatever the order of the link and the loss, and
   * spent by the one reattach it allows.
   */
  #linkWasDown = false;
  #stopLink: (() => void) | undefined;
  #link: LinkView | undefined;
  #linkError: string | undefined;

  readonly #fit = new FitAddon();
  #acks = new AckBatcher(ACK_THRESHOLD_BYTES);
  /** Output on its way to xterm.js, parsed in turns shared with other panes. */
  readonly #output: Lane;
  readonly #input: InputQueue;
  readonly #listeners = new Set<Listener>();
  readonly #openLink: ((url: string) => void) | undefined;
  readonly #runtime: TerminalRuntimeEvents | undefined;
  /** Whether this pane is a pane of a control-mode client, whose queries tmux answers itself. */
  #controlPane = false;
  #verifiedNotePasteEpoch: number | undefined;
  /** Cursor position queries (DSR 6) a tmux pane's program sent, not yet answered. */
  #cursorQueries = 0;
  /** The last bytes of output, where a query may have started. */
  #queryTail = new Uint8Array(0);
  readonly #mac: boolean;
  #integratedShell: string | undefined;
  #accepting: PendingCompletion | undefined;
  #onAccept: AcceptListener | undefined;
  #onInput: ((data: string) => void) | undefined;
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
  /**
   * The screen is a cached one: input stays locked until a session sends a
   * fresh screen, even once it is attached again (spec 4.6-R7).
   */
  #staleScreen = false;
  /** Bytes of the current session given to xterm, and those it parsed. */
  #sessionWritten = 0;
  #sessionParsed = 0;
  #finalOutput: { bytes: number; finish: () => void } | undefined;
  /**
   * Where the current session's first screen ends: the bytes written before
   * the backend's mark that it was complete. `undefined` before the mark.
   */
  #drawnAt: number | undefined;
  /** xterm has applied the current session's first screen. */
  #screenDrawn = false;
  /**
   * The current attach is a client on a PTY (tmux's own, or Herdr's). One
   * that cannot mark its first screen and cannot be asked to (`#unmarked`: a
   * Herdr client) gives no boundary to wait for: its output is held, the
   * cached screen stays, and the person may show the live session, read
   * only.
   */
  #ptyAttach = false;
  #unmarked = false;
  /** The current attach's client marks no first screen (tmux before 3.2). */
  #markless = false;
  /**
   * Asks tmux to draw the current attach's whole screen again and mark the
   * stream after it: the same empty chunk as a first screen's mark. Only for
   * tmux's own client on a PTY; a Herdr client cannot be asked.
   */
  #checkScreen: (() => Promise<void>) | undefined;
  /** Screen checks run for the current attach, until its screen is fresh. */
  #checking = false;
  #checkTimer: ReturnType<typeof setTimeout> | undefined;
  readonly #checkRetryMs: number;
  /**
   * The output of an attach that opens over a cached screen, held until the
   * attach resolves and says whether it marks its first screen: only then is
   * it known whether the cached screen stays on show or goes first.
   */
  #held: (Uint8Array | GridSize)[] | undefined;
  #orderedGrid = false;
  #pendingGrids = 0;
  #screenGap = false;
  #screenEpoch = 0;
  #checkpointUnavailable = false;
  #lastPhysicalGrid: GridSize | undefined;
  #checkpointWriting = false;
  #checkpointPrefix: Uint8Array | undefined;
  #screenReplay:
    | {
        size: GridSize;
        contents: string;
        prefix: Uint8Array;
        following: (Uint8Array | GridSize)[];
        bytes: number;
      }
    | undefined;
  #gridPending: (Uint8Array | GridSize)[] = [];
  #gridHead = 0;
  /** The next attach sets the cached screen aside, as the person asked. */
  #setAsideCache = false;
  /**
   * This attach moved the cached screen to the scrollback before its own
   * output: the screen holds only what the attach drew (the backend drops
   * what a login printed before the client ran).
   */
  #cacheAside = false;
  /**
   * Moves the cached screen aside once xterm has parsed every byte of the
   * streams before this attach. Old output may still wait in the output
   * lane: a reset written before it would leave that output on the screen
   * the person takes input over.
   */
  #asidePending: (() => void) | undefined;
  /**
   * xterm applied the reset that moved the cached screen aside: only from
   * then does the bar say the screen is the session's own. Until then the
   * old screen may still show, and the bar keeps its cached time.
   */
  #asideShown = false;
  /** The person asked to discard the cached screen and show the live session. */
  #discarding = false;
  /**
   * xterm applied the reset that discarded the cached screen: from then on
   * the screen holds only what the attach wrote, read only, and the bar says
   * so.
   */
  #discardShown = false;
  /** The live screen of a marked attach waited `#markWaitMs` for its mark in vain. */
  #markOverdue = false;
  #markTimer: ReturnType<typeof setTimeout> | undefined;
  readonly #markWaitMs: number;
  /** When the screen was cached, for the Cached bar. */
  #cachedSince: number | undefined;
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
  readonly #watchOutputs: ((session: number, size: GridSize) => void) | undefined;
  readonly #openOutput: ((output: FullOutputSpec, title: string) => void) | undefined;
  /** The id of the block a jump chose. */
  #chosen: number | undefined;
  readonly #chosenListeners = new Set<() => void>();
  readonly #suggestions: HistorySuggestionSource | undefined;
  readonly #paths: PathSource | undefined;
  #directoryReportsAllowed = true;
  #nextDirectory: DirectoryReport | undefined;
  #promptDirectory: DirectoryReport | undefined;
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
  /** An agent CLI typed in a plain local shell, for its tab's mark. */
  #foreground: ForegroundWatch | undefined;
  #session: TerminalSession | undefined;
  #watchSize: GridSize | undefined;
  #desktopControl:
    | { local: boolean; revision: number; pending?: boolean; error?: string }
    | undefined;
  #opening = false;
  #startupClipboard: string[] = [];
  #startupClipboardBytes = 0;
  #coalescedClipboard = 0;
  #clipboardSkipped: { sessionId: number; count: number } | undefined;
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
   * Keep credit until acknowledged or this open is retired. Losing credit
   * can leave a live session paused for good.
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
      watchOutputs?: (session: number, size: GridSize) => void;
      /** Shows a command's full output. */
      openOutput?: (output: FullOutputSpec, title: string) => void;
      /** The highlight rules for this pane's host, or the defaults. */
      highlights?: HighlightSource;
      /** The trigger rules for this pane's host, and what to do when one fires. */
      triggers?: { source: TriggerSource; fired: (batch: FiredBatch) => void };
      /** For a pane that attaches a persistent session. */
      runtime?: TerminalRuntimeEvents;
      /** Starts a new session in this pane's place, offered once its session is gone. */
      newSession?: () => void;
      resumeConversation?: () => void | (() => void);
      hasChatDraft?: () => boolean;
      rescan?: () => void;
      /** Runs Start core on the host of this pane's Herdr session, asking SSH questions through `ask`. */
      startHerdr?: (
        ask: (prompt: PromptKind, withdrawn?: AbortSignal) => Promise<AnswerSpec>,
      ) => Promise<void>;
      /**
       * For a pane of a session that is attached by its key: the app
       * reattaches the tab when the link returns. Used by panes that
       * cannot attach by themselves (a window's pane of a control client).
       */
      reattach?: () => void;
      /**
       * For a window's pane of a control client: Try again asks the app to
       * attach the session's key instead when that client has ended. `true`
       * when it did, `false` when the pane may open again as it was.
       */
      retryByKey?: () => boolean;
      /**
       * Asked before any reattach on its own: `false` while the person has
       * the session detached on purpose.
       */
      mayReattach?: () => boolean;
      /**
       * Called when the spec this terminal opens changes by itself, as when a
       * created session becomes an attach of its key: what is kept of the
       * pane changes with it, though no tab or pane did.
       */
      specChanged?: () => void;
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
      /** How long a marked live screen waits for its mark; `MARK_WAIT_MS` by default. */
      markWaitMs?: number;
      /** The first wait for a screen check's mark; `CHECK_RETRY_MS` by default. */
      checkRetryMs?: number;
      /** Called after a per-host clipboard allow persists updated host settings. */
      onClipboardHostAllowed?: (hostId: string, settings: readonly SettingView[]) => void;
    } = {},
  ) {
    this.#sessions = sessions;
    this.#markWaitMs = options.markWaitMs ?? MARK_WAIT_MS;
    this.#checkRetryMs = options.checkRetryMs ?? CHECK_RETRY_MS;
    this.#zmodem = options.zmodem;
    this.#stopZmodem = options.zmodem?.subscribe(() => this.#notify());
    this.#spec = options.spec ?? LOCAL;
    if (this.#spec.kind === "local") {
      this.#foreground = new ForegroundWatch(
        () => this.#session?.foreground?.() ?? Promise.resolve({ running: false, agent: null }),
        () => this.#notify(),
      );
    }
    this.#controlPane = this.#spec.kind === "runtime" && this.#spec.control !== undefined;
    this.#savedLinkHost =
      this.#spec.kind === "host" ||
      ((this.#spec.kind === "runtime" || this.#spec.kind === "runtime-new") && options.hostLinks)
        ? this.#spec.hostId
        : undefined;
    this.#hostLinks = options.hostLinks;
    this.openFresh = options.openFresh;
    this.restoredLocal = options.restoredLocal === true;
    this.chooseFolder = options.chooseFolder;
    this.changeSavedFolder = options.changeSavedFolder;
    this.#checkRestoreFolder = options.checkRestoreFolder;
    this.#runtime = options.runtime;
    this.newSession = options.newSession;
    this.resumeConversation = options.resumeConversation;
    this.#hasChatDraft = options.hasChatDraft;
    this.rescan = options.rescan;
    const startHerdr = options.startHerdr;
    this.startHerdr = startHerdr
      ? () => startHerdr((prompt, withdrawn) => this.#ask(prompt, withdrawn))
      : undefined;
    this.#reattach = options.reattach;
    this.#watchOutputs = options.watchOutputs;
    this.#openOutput = options.openOutput;
    this.#retryByKey = options.retryByKey;
    this.#mayReattach = options.mayReattach;
    this.#specChanged = options.specChanged;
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
    let agentQuery: { epoch: number; reply: RegExp } | undefined;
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
        agentQuery = undefined;
        const first = this.#outputEpochs[0];
        if (first?.epoch === this.#openEpoch) {
          this.#sessionParsed += bytes;
          if (this.#finalOutput && this.#sessionParsed >= this.#finalOutput.bytes) {
            const { finish } = this.#finalOutput;
            this.#finalOutput = undefined;
            finish();
          }
          this.#checkDrawn();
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
        if (this.#asidePending && this.#onlyCurrentOutput()) this.#asidePending();
        if (this.#gridPending.length && !this.#outputEpochs.length) this.#drainDisplay();
        if (this.#screenReplay && !this.#outputEpochs.length) this.#renderCheckpoint();
        // Drain old output in order, but only credit the PTY that supplied it.
        if (first?.epoch !== this.#openEpoch) return;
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
            if (session === this.#session && data.includes("\r")) this.#foreground?.poke();
          }),
        writeReply: async (data, epoch) => {
          // A reply answers a query of one PTY epoch; it never reaches the next.
          if (epoch !== this.#openEpoch) return;
          await this.#withWritable(async (session) => {
            if (session.writeReply) await session.writeReply(data);
            else await session.write(data);
          });
        },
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
      observeHistory(this.terminal, this.#recorder, () =>
        this.#recorder?.scroll(this.#config.scrollback),
      );
    // Shell integration (OSC 133): where prompts, commands, and output start,
    // and how each command ended. Other handlers still see the sequence.
    const mark = () => this.terminal.registerMarker(0);
    const cursorX = () => this.terminal.buffer.active.cursorX;
    this.#marks = new ShellMarks(mark, cursorX);
    this.#blocks = new BlockTracker({
      mark: (edge) => markBlockCell(this.terminal, edge),
      cursorX,
      now: () => Date.now(),
      commandText: (command, x, until) =>
        this.#bufferText(command.line, x, until ? until.line : command.line + 1),
    });
    this.find = new TerminalFind(this.terminal, {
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
    });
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
    // Capture redraws start by restoring the normal screen. That invalidates
    // note delivery evidence even when an older tmux cannot report mode 2004
    // and ordinary keyboard paste keeps using xterm's last known setting.
    for (const final of ["h", "l", "r"]) {
      this.terminal.parser.registerCsiHandler({ prefix: "?", final }, (params) => {
        if (this.#controlPane && this.#outputEpochs[0]?.epoch === this.#openEpoch) {
          for (const mode of params) {
            if (mode === 2004)
              this.#verifiedNotePasteEpoch = final === "h" ? this.#openEpoch : undefined;
            else if (mode === 47 || mode === 1047 || mode === 1049)
              this.#verifiedNotePasteEpoch = undefined;
          }
        }
        return false;
      });
    }
    // iTerm2 shell integration identifies itself separately from its OSC 133
    // prompt marks. Remember only a bounded shell name for this session.
    this.terminal.parser.registerOscHandler(1337, (data) => {
      if (data.startsWith("ShellIntegrationVersion=")) {
        this.#integratedShell =
          data.length <= 96
            ? /^ShellIntegrationVersion=[0-9]+;shell=([a-zA-Z0-9_-]+)$/u.exec(data)?.[1]
            : undefined;
      }
      return false;
    });
    const localTaskFolder = (dir: DirectoryReport | undefined) =>
      dir &&
      (dir.authority === "" ||
        dir.authority === "localhost" ||
        dir.authority === this.#initialDirectoryHost)
        ? dir.path
        : undefined;
    this.terminal.parser.registerOscHandler(7, (data) => {
      if (this.#config.shellIntegration && this.#parsingCurrentOutput()) {
        this.#nextDirectory = this.#directoryReportsAllowed ? directoryReport(data) : undefined;
        if (this.#directoryReportsAllowed)
          this.#taskPorts.prompt(localTaskFolder(this.#nextDirectory));
        this.#promptDirectory = undefined;
      }
      return false;
    });
    this.terminal.parser.registerOscHandler(133, (data) => {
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
              ? localTaskFolder(this.#promptDirectory)
              : undefined;
          this.#taskPorts.start(folder, folder ? options.taskPortChecker(folder) : undefined, mark);
        } else if (/^D(?:;|$)/u.test(data)) {
          this.#taskPorts.end(data, this.terminal.buffer.active);
        }
        const previous = this.#marks.promptMarker;
        this.#marks.handle(data);
        if (/^[CD](?:;|$)/u.test(data)) {
          this.#directoryReportsAllowed = data.startsWith("D");
          this.#nextDirectory = undefined;
          this.#promptDirectory = undefined;
        } else if (/^A(?:;|$)/u.test(data)) {
          this.#directoryReportsAllowed = true;
        } else if (this.#marks.promptMarker && this.#marks.promptMarker !== previous) {
          this.#directoryReportsAllowed = false;
          this.#promptDirectory = this.#nextDirectory;
          // The login shell may report its machine name even for a local pane
          // or an SSH alias. Learn that spelling only from the first marked prompt
          // before user input, never from a later shell or a nested SSH command.
          if (
            this.#firstDirectoryPrompt &&
            (this.spec.kind === "local" || this.spec.kind === "host") &&
            this.#typingRevision === this.#directoryStartInput
          )
            this.#initialDirectoryHost = this.#nextDirectory?.authority;
          this.#taskPorts.prompt(localTaskFolder(this.#promptDirectory));
          this.#firstDirectoryPrompt = false;
          this.#nextDirectory = undefined;
        }
        if (SHELL_KINDS.has(this.#spec.kind)) {
          const outputKey =
            segment?.kind === "begin" ? `${this.#openEpoch}:${segment.ordinal}` : undefined;
          this.#blocks.handle(data, this.#promptDirectory?.path, outputKey);
          this.#notify();
        }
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
      if (bell === "off") return;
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
    if (this.#spec.kind === "plain-agent" && tracksUserInput) {
      for (const { id, param, reply } of AGENT_QUERIES) {
        this.terminal.parser.registerCsiHandler(id, (params) => {
          const epoch = this.#outputEpochs[0]?.epoch;
          if (epoch !== undefined && params.length === 1 && params[0] === param)
            agentQuery = { epoch, reply };
          // xterm's built-in handler emits onData synchronously with the actual reply.
          return false;
        });
      }
    }
    this.terminal.onData((raw) => {
      this.#lastInteractionAt = Date.now();
      const fromUser = userInput;
      userInput = false;
      const query = agentQuery;
      agentQuery = undefined;
      // Retired output can still make xterm reply after its replacement opens.
      // This also covers emulator replies outside the native recorder's four queries.
      if (
        this.#spec.kind === "plain-agent" &&
        tracksUserInput &&
        !fromUser &&
        !this.#parsingCurrentOutput()
      )
        return;
      if (query && !fromUser && query.reply.test(raw)) {
        if (this.#emulatorLocked || this.#transferring() || query.epoch !== this.#openEpoch) return;
        const pending = this.#handoffReplies;
        if (pending) {
          // The native recorder tracks up to 32 unanswered queries per session.
          if (pending.data.length < 32) pending.data.push(raw);
        } else this.#input.push({ kind: "reply", data: raw, epoch: query.epoch });
        return;
      }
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
          !this.#controlPane &&
          this.#outputEpochs[0]?.epoch === this.#openEpoch
        )
          this.#input.push({ kind: "text", data: raw });
        return;
      }
      // tmux answers its panes' queries itself: an answer from here would
      // reach the program twice.
      if (this.#controlPane && this.#isReply(raw)) return;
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
      if (!this.inputLocked) {
        this.#used = true;
        const send = () => this.#input.push({ kind: "bytes", data: binaryStringToBytes(data) });
        if (this.#accepting) this.#accepting.follow.push(send);
        else send();
      }
    });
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

  #watchLink(): void {
    const host = this.#savedLinkHost;
    if (!host || this.#stopLink || !this.#hostLinks) return;
    this.#stopLink = this.#hostLinks.subscribe(
      host,
      (link) => {
        this.#link = link;
        this.#linkError = undefined;
        if (!linkIsUp(link)) this.#linkWasDown = true;
        this.#refreshCached();
        this.#linkChanged(link);
      },
      (error) => this.#linkFailed(error),
    );
  }

  /**
   * A session attached by its key does not stay cached when its link comes
   * back: it attaches the same key and witness again, with `attach-session`
   * and never `new-session`. The host is asked first, so a server that
   * restarted shows its error, with New session, and not a stale screen.
   * Only a link seen down since the pane was cached counts, or a reconnect
   * the user asked for. Input stays locked until the session sends a fresh
   * screen (spec 4.6-R7).
   */
  #linkChanged(link: LinkView): void {
    const spec = this.#spec;
    if (this.#disposed || this.#status.kind !== "cached" || spec.kind !== "runtime") return;
    if (!linkIsUp(link)) return;
    if (!this.#linkWasDown) return;
    // Detached on purpose: the link coming back attaches nothing.
    if (this.#mayReattach?.() === false) return;
    this.#linkWasDown = false;
    if (spec.control !== undefined) {
      this.#reattach?.();
      return;
    }
    // The screen is the user's work: it stays, as after any lost connection,
    // and so do the Cached bar and the lock until the fresh screen is in.
    this.#afterLoss = true;
    // A Herdr session runs no Herdr command by itself: it waits.
    if (isHerdr(spec)) this.#setSpec({ ...spec, waiting: true });
    this.#open();
  }

  /**
   * Keeps input locked until this pane's session has sent a fresh screen:
   * for a pane that takes the place of a cached one, whose keys must not
   * reach the session before it shows what is there (spec 4.6-R7).
   */
  lockUntilFreshScreen(): void {
    if (this.#staleScreen) return;
    this.#staleScreen = true;
    this.terminal.options.disableStdin = this.#emulatorLocked;
    this.#notify();
  }

  /** Input waits for this pane's session to send a fresh screen. */
  get awaitingFreshScreen(): boolean {
    return this.#staleScreen;
  }

  /** The current session's first screen is in once xterm parsed up to its mark. */
  #checkDrawn(): void {
    if (this.#screenDrawn || this.#drawnAt === undefined) return;
    if (this.#sessionParsed < this.#drawnAt) return;
    this.#screenDrawn = true;
    this.#maybeFresh();
  }

  /**
   * A stale screen counts as fresh once the open after it resolved and xterm
   * applied that session's first screen up to the backend's mark. The pane's
   * own session is the authority for its screen: the host's inventory may
   * still be cached or unreadable, which its row says, and that keeps no
   * keys from a pane that shows what is there. What the session prints after
   * the mark does not matter.
   */
  #maybeFresh(): void {
    if (!this.#staleScreen || !this.#session || !this.#screenDrawn) return;
    this.#screenFresh();
  }

  /**
   * The attach is live on a PTY and its first screen's mark has not come:
   * the person may set the cached screen aside and attach again, to the live
   * screen alone. Input never opens over the cached screen without the mark.
   */
  get canShowLive(): boolean {
    return (
      !this.#disposed &&
      this.#staleScreen &&
      this.#ptyAttach &&
      !this.#unmarked &&
      !this.#cacheAside &&
      this.#session !== undefined &&
      !this.#opening
    );
  }

  /**
   * The person set the cached screen aside: it is in the scrollback, and the
   * screen shows this attach's output, read only until its first screen's
   * mark.
   */
  get liveReadOnly(): boolean {
    return (
      !this.#disposed &&
      this.#staleScreen &&
      this.#asideShown &&
      this.#session !== undefined &&
      !this.#opening
    );
  }

  /**
   * Attached again by a client that marks no first screen and cannot be
   * asked to (a tmux client whose terminal the backend could not name). Nothing says when its screen is complete, so
   * the cached screen stays, input stays locked and the attach's output is
   * held, unparsed and unacknowledged, so the backend's flow control bounds
   * it. The person may discard the cached screen and show the session.
   */
  get canShowLiveSession(): boolean {
    return (
      !this.#disposed &&
      this.#staleScreen &&
      this.#unmarked &&
      !this.#discarding &&
      this.#held !== undefined &&
      this.#session !== undefined &&
      !this.#opening
    );
  }

  /**
   * Discards the cached screen, its scrollback too, and shows the session's
   * output from the attach's start: a full reset, then every byte the attach
   * wrote. The reset waits for the streams before this attach to be parsed,
   * so none of their output lands after it. Input stays locked: the client
   * says nowhere when its screen is complete, and a redraw may still be on
   * its way, so nothing verifies a fresh screen to open it over (spec
   * 4.6-R7, 4.6-R10).
   */
  showLiveSession(): void {
    if (!this.canShowLiveSession) return;
    this.#discarding = true;
    const epoch = this.#openEpoch;
    const apply = () => {
      this.#asidePending = undefined;
      if (this.#disposed || epoch !== this.#openEpoch) return;
      this.terminal.write("\u001bc\u001b[3J", () => {
        if (epoch !== this.#openEpoch) return;
        this.#discardShown = true;
        this.#notify();
      });
      const waiting = this.#held ?? [];
      this.#held = undefined;
      for (const data of waiting) this.#write(data);
    };
    if (this.#onlyCurrentOutput()) apply();
    else this.#asidePending = apply;
    this.#notify();
    this.focus();
  }

  /**
   * A marked attach starts waiting for its mark. Past the bound the mark may
   * never come (a `Sync` that terminal-overrides took away): the pane asks
   * tmux for a screen check, or, for a client that cannot be asked, the bar
   * says the mark may never come. Input stays locked, and the mark still
   * opens it if it comes.
   */
  #waitForMark(): void {
    clearTimeout(this.#markTimer);
    const epoch = this.#openEpoch;
    this.#markTimer = setTimeout(() => {
      this.#markTimer = undefined;
      if (this.#disposed || !this.#staleScreen || epoch !== this.#openEpoch) return;
      this.#markOverdue = true;
      this.#startChecks();
      this.#notify();
    }, this.#markWaitMs);
  }

  /**
   * Asks tmux to draw the attach's whole screen again and to mark the stream
   * after it, and asks again until the screen is fresh. The host makes a new
   * token for each request, after this attach's output so far, and strips
   * it from the stream: the mark that comes is the redraw's end, and nothing
   * the pane printed before the request can stand for it. A request that
   * fails, or whose mark is lost to a slow terminal, is asked again later,
   * the wait doubling up to `CHECK_MAX_MS`.
   */
  #startChecks(): void {
    const check = this.#checkScreen;
    if (!check || this.#checking) return;
    this.#checking = true;
    const epoch = this.#openEpoch;
    let wait = this.#checkRetryMs;
    const ask = () => {
      this.#checkTimer = undefined;
      if (this.#disposed || epoch !== this.#openEpoch || !this.#staleScreen) return;
      if (this.#screenDrawn) return;
      void check()
        .catch(() => {
          // No live link, or the client went: the next attempt asks again.
        })
        .finally(() => {
          if (this.#disposed || epoch !== this.#openEpoch || !this.#staleScreen) return;
          this.#checkTimer = setTimeout(ask, wait);
          wait = Math.min(wait * 2, CHECK_MAX_MS);
        });
    };
    ask();
  }

  /**
   * The cached screen was discarded and the screen shows the session's own
   * output, read only: its client never says when its screen is complete.
   */
  get liveSessionReadOnly(): boolean {
    return (
      !this.#disposed &&
      this.#staleScreen &&
      this.#discarding &&
      this.#discardShown &&
      this.#session !== undefined &&
      !this.#opening
    );
  }

  /** Every byte xterm still has to parse is the current attach's. */
  #onlyCurrentOutput(): boolean {
    return this.#outputEpochs.every((queued) => queued.epoch === this.#openEpoch);
  }

  /**
   * Attaches the session again with the cached screen moved to the
   * scrollback first, so all the pane shows is what the new attach draws.
   */
  showLive(): void {
    if (!this.canShowLive) return;
    const session = this.#session;
    this.#session = undefined;
    // The new attach waits for this one's close, as a replacement does.
    this.#openGate = session?.close().catch(ignoreEndedSession);
    this.#setAsideCache = true;
    this.#open();
    // The bar's button goes; keys wait here, locked, for the new attach.
    this.focus();
  }

  /**
   * Moves the cached screen into the scrollback, where it stays readable,
   * and leaves an empty screen for the live one. Old output parsed after
   * the loss may have entered the alternate screen, set scroll margins or
   * turned modes on again: the normal screen with its full height is
   * restored first, or line feeds would scroll only a region of it and
   * leave old rows on the screen.
   */
  #setCacheAside(applied: () => void): void {
    const rows = this.terminal.rows;
    this.terminal.write(
      `${plainModes(this.terminal)}\u001b[r\u001b[${rows};1H${"\n".repeat(rows)}\u001b[H`,
      applied,
    );
  }

  /** Shows the Cached bar again over the stale screen, or brings it up to date. */
  #showCached(): void {
    if (this.#status.kind === "cached") {
      // A new status, so the view draws the bar again with Show live screen.
      this.#setStatus({ ...this.#status });
      return;
    }
    this.#setStatus({
      kind: "cached",
      since: this.#cachedSince ?? Date.now(),
      link: this.#link,
      error: this.#linkError,
    });
  }

  #screenFresh(): void {
    if (this.#disposed || !this.#staleScreen || !this.#session) return;
    this.#staleScreen = false;
    clearTimeout(this.#markTimer);
    this.#markTimer = undefined;
    clearTimeout(this.#checkTimer);
    this.#checkTimer = undefined;
    if (this.#status.kind === "cached") {
      this.#setStatus({ kind: "running" });
    } else {
      this.terminal.options.disableStdin = this.#emulatorLocked;
      this.#notify();
    }
  }

  /**
   * The person's Rescan of a waiting Herdr session: the backend reads the
   * core with the Herdr command, checks this key against it, and attaches.
   * The pane said beforehand that the command starts a stopped core.
   * `origin` is what the tree row the person attached from says of it.
   */
  rescanHerdr(origin?: HerdrOrigin): void {
    const spec = this.#spec;
    if (this.#status.kind !== "failed" || this.#status.waiting !== true) return;
    if (spec.kind !== "runtime") return;
    this.#setSpec({ ...(origin ? withOrigin(spec, origin) : spec), waiting: false });
    // Keep the cached screen locked until the new viewer parses its first paint.
    this.retry();
  }

  #linkFailed(error: unknown): void {
    this.#linkError = errorMessage(error);
    this.#refreshCached();
  }

  #refreshCached(): void {
    if (this.#disposed || this.#status.kind !== "cached") return;
    this.#setStatus({ ...this.#status, link: this.#link, error: this.#linkError });
  }

  /** Reconnects the supervised host now. */
  reconnectNow(): void {
    if (this.#status.kind !== "cached" || !this.#savedLinkHost || !this.#hostLinks) return;
    this.#linkWasDown = true;
    void this.#hostLinks
      .reconnect(this.#savedLinkHost, (prompt, withdrawn) => this.#ask(prompt, withdrawn))
      .catch((error: unknown) => this.#linkFailed(error));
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
    if (this.#chatLocked) return undefined;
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
    if (spec.kind === "runtime" || spec.kind === "plain-agent") {
      const gone =
        spec.kind === "runtime"
          ? status.kind === "failed" &&
            (status.code === "session_changed" || status.code === "session_gone")
          : spec.exited && status.kind === "exited";
      if (gone && spec.conversation?.hostId === spec.hostId) return spec.conversation;
    }
    return undefined;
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
    if (spec.kind !== "plain-agent" && spec.kind !== "runtime") return;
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
   * The backend confirmed the session. A created session becomes an attach
   * of its key, so a reconnect or a retry can never create another.
   */
  #attached(info: RuntimeAttached): void {
    if (this.#disposed) return;
    this.#controlPane = info.path === "control";
    this.#ptyAttach = info.path === "pty";
    this.#checkScreen = info.path === "pty" ? info.checkScreen : undefined;
    // A client tmux can be asked to mark a redraw of is never unmarked: the
    // screen check marks what its first screen does not.
    this.#unmarked = info.path === "pty" && !info.firstScreenMark && !info.checkScreen;
    this.#markless = info.path === "pty" && !info.firstScreenMark;
    const spec = this.#spec;
    if (spec.kind === "runtime-new") {
      this.#setSpec({
        kind: "runtime",
        hostId: spec.hostId,
        label: spec.label,
        key: info.key,
        witness: info.witness,
        ...(spec.project === undefined ? {} : { project: spec.project }),
      });
      this.#specChanged?.();
    } else if (spec.kind === "runtime" && isHerdr(spec) && info.path === "pty" && info.herdr) {
      // The names come from the record the attach's check verified.
      const { session, space } = info.herdr;
      if (spec.session !== session || spec.space !== space) {
        this.#setSpec(withOrigin(spec, info.herdr));
        this.#specChanged?.();
      }
    }
    this.#runtime?.attached(info);
  }

  /**
   * A create made its session and failed after that. The terminal turns into
   * an attach of that key, so Try again never creates a second session.
   */
  #created(info: Parameters<RuntimeEvents["created"]>[0]): void {
    if (this.#disposed) return;
    const spec = this.#spec;
    if (spec.kind !== "runtime-new") return;
    this.#setSpec({
      kind: "runtime",
      hostId: spec.hostId,
      label: spec.label,
      key: info.key,
      witness: info.witness,
      ...(spec.project === undefined ? {} : { project: spec.project }),
    });
    this.#specChanged?.();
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
    if (this.#status.kind !== "cached" || !this.#savedLinkHost || !this.#hostLinks) return;
    void this.#hostLinks
      .cancel(this.#savedLinkHost)
      .catch((error: unknown) => this.#linkFailed(error));
  }

  /** A tmux control stream names the individual pane that receives these keys. */
  get tmuxControlPane(): boolean {
    return (
      this.#controlPane &&
      this.spec.kind === "runtime" &&
      this.spec.key.instance.startsWith("tmux:")
    );
  }

  /** Whether the pane can accept user input now. */
  get inputLocked(): boolean {
    return (
      this.#finalOutput !== undefined ||
      this.#screenLocked ||
      (this.#status.kind !== "running" && sessionHost(this.#spec) !== undefined)
    );
  }

  #chatLocked = false;
  #handoffReplies: { epoch: number; data: string[] } | undefined;

  /** Prevent queued keys and delayed confirmations crossing a process handoff. */
  async setChatInputLocked(
    locked: boolean,
    release: "resume" | "retire" = "resume",
  ): Promise<void> {
    if (this.#chatLocked === locked || this.#disposed) return;
    if (
      locked &&
      (!this.#input.idle ||
        this.#pasteQueue.length > 0 ||
        this.#accepting ||
        this.#prompts.length > 0)
    ) {
      throw new Error(
        "Raw input is pending. Finish typing or resolve the confirmation before opening Chat.",
      );
    }
    const replies = this.#handoffReplies;
    // Raw can still issue queries while the user decides whether to trust Chat.
    // A replacement starts its own buffer in #open, even if the old exit is late.
    this.#handoffReplies =
      locked && this.#spec.kind === "plain-agent" && this.#session
        ? { epoch: this.#openEpoch, data: [] }
        : undefined;
    this.#chatLocked = locked;
    this.#input.clear();
    this.#clearPasteQueue();
    this.#accepting = undefined;
    this.terminal.options.disableStdin = this.#emulatorLocked;
    if (
      !locked &&
      release === "resume" &&
      this.#status.kind === "running" &&
      replies?.epoch === this.#openEpoch &&
      this.#session &&
      !this.#screenLocked &&
      !this.#transferring()
    ) {
      for (const data of replies.data)
        this.#input.push({ kind: "reply", data, epoch: replies.epoch });
    }
    this.#notify();
    if (locked) await this.invalidateInput();
  }

  get #screenLocked(): boolean {
    return this.#chatLocked || this.#emulatorLocked;
  }

  /** xterm suppresses its own replies with stdin disabled. Only the handoff's
   * buffered PTY may collect them while user input stays locked. */
  get #emulatorLocked(): boolean {
    return (
      (this.#chatLocked && !this.#handoffReplies) ||
      this.#screenGap ||
      this.#desktopControl?.local === false ||
      this.#afterLoss ||
      this.#staleScreen ||
      this.#status.kind === "cached"
    );
  }

  /** Hears what the user types here, for broadcast input. */
  setInputListener(listener: ((data: string) => void) | undefined, accept?: AcceptListener): void {
    this.#onAccept = accept;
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
    const tmux = this.#spec.kind === "runtime" && this.#spec.key.instance.startsWith("tmux:");
    if (tmux && !this.#controlPane) {
      // The ordinary tmux client enables paste on its outer PTY independently of the pane.
      return (
        "This tmux attachment cannot verify the agent pane’s paste mode. " +
        (savedNotes
          ? "Your notes are saved. Copy the preview or choose another agent."
          : "Choose another agent.")
      );
    }
    if (
      this.terminal.modes.bracketedPasteMode &&
      (!tmux || this.#verifiedNotePasteEpoch === this.#openEpoch)
    ) {
      return undefined;
    }
    const hint = tmux
      ? " Stock tmux 3.7 or later can report the pane’s existing mode on reattach."
      : "";
    return (
      "Could not verify bracketed paste. " +
      (savedNotes ? "Your notes are saved. " : "") +
      "Enable bracketed paste in this agent while the tab is open, or choose another agent." +
      hint
    );
  }

  /** Whether the shell is asking for a password or another secret now. */
  get atSecretPrompt(): boolean {
    return atSecretPrompt(this.terminal.buffer.active);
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

  /**
   * Whether `data` is what xterm.js answered to a program's query, not a
   * key: a cursor report only while one was asked for, since Shift+F3
   * sends the same bytes.
   */
  #isReply(data: string): boolean {
    if (!TERMINAL_REPLY.test(data)) return false;
    // oxlint-disable-next-line no-control-regex -- a cursor position report
    if (!/^\u001b\[\??\d+;\d+R$/u.test(data)) return true;
    if (this.#cursorQueries === 0) return false;
    this.#cursorQueries -= 1;
    return true;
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
    const pasted = pastedText(data);
    this.#typeInput(
      pasted === undefined ? data : asPaste(pasted, this.terminal.modes.bracketedPasteMode),
      { checkPaste: true },
    );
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
    if (!this.#automatic) this.#accepting = undefined;
    const delivery = this.#claimDelivery();
    this.#used = true;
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
    this.#typeInput(data, {
      checkPaste: options?.paste === true,
      ...(options?.pasteConfirmed ? { pasteConfirmed: true } : {}),
      ...(options?.broadcast ? { broadcast: true } : {}),
    });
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
    // The Raw draft tracker recognizes a bracketed paste only as a whole write.
    const isolated = this.#spec.kind === "plain-agent" && pastedText(data) !== undefined;
    this.#input.push({ kind: "text", data, isolated });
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
    return !this.#disposed && (!parsing || parsing.epoch === this.#openEpoch);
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

  async #drainClipboard(sessionId: number): Promise<void> {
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

  /** The backend's id for the session running now, if one is. */
  get sessionId(): number | undefined {
    return this.#session?.id;
  }

  /** The tmux pane displayed by the running control-mode session. */
  get tmuxPane(): number | undefined {
    return this.#status.kind === "running" ? this.#session?.tmuxPane : undefined;
  }

  /** Pane shown in the last successfully attached stream, including its cached screen. */
  get lastAttachedTmuxPane(): number | undefined {
    return this.#lastAttachedTmuxPane;
  }
  #lastAttachedTmuxPane: number | undefined;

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
    this.#filledKey = prompt.key;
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
  #filledKey: string | undefined;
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
      this.#filledKey === tail.key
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
      this.#filledKey = undefined;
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
  getScreenGap = () => this.#screenGap;
  getCheckpointUnavailable = () => this.#checkpointUnavailable;

  resumeLiveOutput(): void {
    if (!this.#session || !this.#screenGap || !this.#checkpointUnavailable) return;
    this.#receiveCheckpoint(
      this.#lastPhysicalGrid ?? { cols: this.terminal.cols, rows: this.terminal.rows },
      "",
      [],
    );
  }

  #loseScreen(request = true): void {
    if (this.#disposed) return;
    this.#checkpointPrefix = undefined;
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
    for (const frames of [this.#held ?? [], this.#gridPending.slice(this.#gridHead)]) {
      for (const frame of frames) {
        if (frame instanceof Uint8Array) discarded += frame.byteLength;
      }
    }
    this.#ackDiscarded(discarded);
    this.#held = undefined;
    this.#gridPending = [];
    this.#gridHead = 0;
    this.#clearPasteQueue();
    this.#accepting = undefined;
    this.#clearGhost();
    this.#closeCompletion();
    this.#input.clear();
    void this.invalidateInput();
    this.terminal.options.disableStdin = true;
    this.#notify();
    if (request) this.#requestScreen();
  }

  #requestScreen(): void {
    const session = this.#session;
    if (session?.recoverScreen) {
      void session.recoverScreen().catch((error: unknown) => {
        if (this.#disposed || this.#session !== session || !this.#screenGap || this.#screenReplay)
          return;
        if (error instanceof SessionCommandError && error.code === "unavailable") {
          this.#checkpointUnavailable = true;
          this.#notify();
        } else {
          ignoreEndedSession(error);
        }
      });
    }
  }

  #receiveCheckpoint(size: GridSize, contents: string, prefix: number[]): void {
    this.#checkpointUnavailable = false;
    this.#lastPhysicalGrid = size;
    // A newly attached view receives its checkpoint before its first live byte.
    if (!this.#screenGap) this.#loseScreen(false);
    if (this.#screenReplay) this.#ackDiscarded(this.#screenReplay.bytes);
    this.#screenReplay = {
      size,
      contents,
      prefix: Uint8Array.from(prefix),
      following: [],
      bytes: 0,
    };
    this.#renderCheckpoint();
  }

  #renderCheckpoint(): void {
    const replay = this.#screenReplay;
    if (!replay || this.#checkpointWriting || this.#outputEpochs.length) return;
    this.#checkpointWriting = true;
    this.#forgetBlocks();
    this.terminal.reset();
    this.terminal.resize(replay.size.cols, replay.size.rows);
    this.#watchSize = replay.size;
    this.#orderedGrid = true;
    // Clear both parsers before the paint. The next live byte may complete
    // an escape sequence restored by this checkpoint.
    this.#lastSubmittedEpoch = this.#openEpoch;
    this.terminal.write(Uint8Array.of(0x18));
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
      for (const frame of replay.following) {
        if (!(frame instanceof Uint8Array)) this.#pendingGrids++;
        this.#write(frame);
      }
      this.terminal.options.disableStdin = this.#emulatorLocked;
      this.#notify();
    });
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
    this.terminal.options.disableStdin = this.#emulatorLocked;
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

  /**
   * Where a reattach over a cached screen stands for the Cached bar, as a
   * primitive for `useSyncExternalStore`. The view reads it through the
   * store, since a getter read in memoized JSX goes stale.
   */
  getLiveSession = (): LiveSessionStep | undefined => {
    if (this.canShowLiveSession) return "offered";
    if (this.liveSessionReadOnly) return "unmarked";
    if (this.#checking && this.#staleScreen && this.#session && !this.#opening) return "checking";
    if (!this.liveReadOnly) return undefined;
    return this.#markOverdue ? "unmarked" : "marking";
  };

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
    // A window of a client that ended is never opened again with its control.
    if (this.#spec.kind === "runtime" && this.#spec.control !== undefined && this.#retryByKey?.()) {
      return;
    }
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

  /** The project picker confirmed a new path. Let the opener resolve it from the project. */
  retryInProjectFolder(): void {
    this.#folderTrial = undefined;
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
      case "runtime":
      case "runtime-new":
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
    return this.#foreground?.agent;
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
    this.#resizeSession();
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

  /** An ordinary shell, serial connection or agent process stays alive after its tab leaves the view.
   * Runtime clients attach to persistent sessions and may release that attachment. */
  get keepsProcessOnSwitch(): boolean {
    if (this.#chatLocked || this.#hasChatDraft?.()) return true;
    return (
      this.#started &&
      this.#spec.kind !== "runtime" &&
      this.#spec.kind !== "runtime-new" &&
      ["starting", "running", "cached"].includes(this.getStatus().kind)
    );
  }

  /** A pending attach can acquire a control client. Wait until its callbacks have registered it. */
  async waitForRuntimeOpen(): Promise<void> {
    if (this.#spec.kind !== "runtime" && this.#spec.kind !== "runtime-new") return;
    await this.waitForOpenOrPrompt();
    if (this.getPrompt()) throw new Error("Answer the SSH prompt before opening a workspace.");
  }

  /** Releases this runtime client's permit and attachment claim before the next layout starts.
   * A failed detach leaves the live handle available for another attempt. */
  async releaseRuntimeForSwitch(): Promise<void> {
    if (this.#spec.kind !== "runtime" && this.#spec.kind !== "runtime-new") return;
    await this.waitForRuntimeOpen();
    const session = this.#session;
    if (!session) return;
    try {
      await session.close();
    } catch (error) {
      if (!isEndedSession(error)) throw error;
    }
    if (this.#session === session) {
      this.#session = undefined;
      this.#setStatus({ kind: "exited", code: null });
    }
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
    if (this.#chatLocked) return;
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
    this.#checkPathEcho?.();
    clearTimeout(this.#markTimer);
    clearTimeout(this.#checkTimer);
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
    const closing = this.#session?.close().catch(ignoreEndedSession);
    // Everything this terminal still owes the session limit: the close it
    // waited for before it opened, an open in flight that will be closed, and
    // its own session's close. A replacement waits for all of them, so a
    // chain of switches never reserves before the oldest permit is back.
    this.closed = Promise.all([this.#heldUntil, this.#inflight, closing]).then(() => undefined);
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

  /** Resume the native chat owner through the usual PTY callbacks and session epoch. */
  async resumeFromChat(receiver: ChatReceiver): Promise<void> {
    const spec = this.#spec;
    if (
      this.#disposed ||
      this.#opening ||
      spec.kind !== "plain-agent" ||
      spec.key?.hostId !== receiver.key.hostId ||
      spec.key.instance !== receiver.key.instance ||
      spec.key.runtimeId !== receiver.key.runtimeId ||
      !spec.conversation
    )
      throw new Error("The selected agent session changed.");
    // Native has already reaped this PTY. Its exit notification can still be in flight.
    this.#session = undefined;
    this.#input.clear();
    this.terminal.reset();
    this.#setStatus({ kind: "starting" });
    this.#open(receiver);
    await this.#inflight;
    if (this.#status.kind !== "running" && this.#status.kind !== "exited") {
      throw new Error(
        this.#status.kind === "failed" ? this.#status.message : "The raw CLI did not resume.",
      );
    }
  }

  #open(fromChat?: ChatReceiver): void {
    // Restored from a tab the person had detached: nothing attaches, and the
    // pane shows it so, as it did when they detached it. The explicit attach
    // replaces this pane with one that opens the key.
    if (this.#spec.kind === "runtime" && this.#spec.detached === true) {
      this.#setStatus({ kind: "exited", code: null });
      return;
    }
    // A Herdr session waits for the person: any Herdr command may start a
    // stopped core, so none runs until they choose (ADR 0044).
    if (this.#spec.kind === "runtime" && this.#spec.waiting === true) {
      this.#setStatus({
        kind: "failed",
        code: undefined,
        message: `Waiting for you. Rescan or start the Herdr core on ${this.#spec.label}.`,
        waiting: true,
        ...(this.#afterLoss ? { afterLoss: true } : {}),
      });
      return;
    }
    // A create keeps one token for all its tries.
    if (this.#spec.kind === "runtime-new" && this.#spec.token === undefined) {
      this.#setSpec({ ...this.#spec, token: creationToken() });
    }
    const abort = new AbortController();
    this.#openingAbort = abort;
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
    const epoch = ++this.#openEpoch;
    this.#desktopControl = undefined;
    this.#watchSize = undefined;
    this.#lastPhysicalGrid = undefined;
    this.#checkpointUnavailable = false;
    this.#orderedGrid = false;
    this.#pendingGrids = 0;
    this.#screenGap = false;
    this.#checkpointPrefix = undefined;
    this.#screenReplay = undefined;
    this.#gridPending = [];
    this.#gridHead = 0;
    this.#handoffReplies = fromChat && this.#chatLocked ? { epoch, data: [] } : undefined;
    this.terminal.options.disableStdin = this.#emulatorLocked;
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
    // A cancelled Chat trust prompt keeps the original PTY and never opens a new one.
    if (epoch > 1) {
      clearTimeout(this.#ackRetry);
      this.#ackRetry = undefined;
      this.#acks = new AckBatcher(ACK_THRESHOLD_BYTES);
      this.#unacknowledged = 0;
      this.#ackInFlight = false;
    }
    this.agentReady = false;
    this.agentResponded = false;
    this.#awaitingAgentResponse = false;
    // The new session's first screen is its own to mark.
    this.#sessionWritten = 0;
    this.#sessionParsed = 0;
    this.#finalOutput = undefined;
    this.#drawnAt = undefined;
    this.#screenDrawn = false;
    this.#ptyAttach = false;
    this.#unmarked = false;
    this.#markless = false;
    this.#checkScreen = undefined;
    this.#checking = false;
    clearTimeout(this.#checkTimer);
    this.#checkTimer = undefined;
    this.#cacheAside = false;
    this.#asidePending = undefined;
    this.#asideShown = false;
    this.#discarding = false;
    this.#discardShown = false;
    this.#markOverdue = false;
    clearTimeout(this.#markTimer);
    this.#markTimer = undefined;
    // Over a cached screen, this attach's output waits for its answer.
    this.#held = this.#staleScreen ? [] : undefined;
    // A pane that took the place of another waits for that one's session to
    // close first, so the two never hold the session limit at once.
    const gate = this.#openGate;
    this.#openGate = undefined;
    const trial = this.#folderTrial;
    const checkFolder =
      trial || (this.#spec.kind === "local" && this.#spec.folder !== undefined)
        ? undefined
        : this.#checkRestoreFolder;
    const sessions: Pick<SessionClient, "open"> =
      gate || checkFolder
        ? {
            open: async (...args) => {
              await gate;
              // Gone while it waited: nothing is opened, so nothing is left
              // to close for the pane that took this one's place.
              if (!current()) throw new Error("the pane was replaced before it opened");
              await checkFolder?.();
              if (!current()) throw new Error("the pane was replaced before it opened");
              return this.#sessions.open(...args);
            },
          }
        : this.#sessions;
    const spec =
      fromChat && this.spec.kind === "plain-agent"
        ? { ...this.spec, fromChat }
        : this.#withAgentRequest(trial?.spec ?? this.spec);
    // The first window can be a placeholder for a different saved window.
    // Keep the opening input lock until this attach has resolved its focus.
    let restoring: Promise<void> | undefined;
    this.#inflight = sessions
      .open(spec, this.#sentSize, {
        runtime: {
          attached: (info) => {
            if (!current()) return;
            this.#attached(info);
            restoring = this.#runtime?.restoringFocus;
          },
          created: (info) => this.#created(info),
          topology: (event) => this.#runtime?.topology(event),
        },
        signal: abort.signal,
        onPrompt: (prompt, withdrawn) =>
          current() ? this.#ask(prompt, withdrawn) : Promise.resolve(CANCEL),
        onScreenGap: () => {
          if (current() && !ended) this.#loseScreen();
        },
        onScreenSnapshot: (size, contents, prefix) => {
          if (current() && !ended) this.#receiveCheckpoint(size, contents, prefix);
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
        onOutput: (data, messageIndex) => {
          if (current()) {
            if (import.meta.env.VITE_TAUMINUS_BENCH === "1" && data.byteLength)
              this.benchmarkOutput?.received(data, messageIndex);
            this.#write(data);
          }
        },
        onExit: (code, lost, outputBytes) => {
          if (ended || !current()) return;
          ended = true;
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
              if (
                !lost &&
                this.#spec.kind === "plain-agent" &&
                (this.#spec.hostId === null || code !== null)
              ) {
                this.#setSpec({ ...this.#spec, exited: true });
                this.#specChanged?.();
              }
              const hostLinkLost = lost && this.spec.kind === "mosh";
              this.#setStatus({ kind: "exited", code, ...(hostLinkLost ? { lost: true } : {}) });
            }
          };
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
            const held = this.#held;
            this.#held = undefined;
            for (const chunk of held ?? []) this.#write(chunk);
          } else finish();
        },
      })
      .then(async (opened) => {
        if (restoring) await restoring;
        release();
        if (!current()) {
          // Stopped or gone while connecting.
          // The pane that took this one's place waits for this close too.
          return opened.close().catch(ignoreEndedSession);
        }
        this.#opening = false;
        const held = this.#held ?? [];
        this.#held = undefined;
        const setAside = this.#setAsideCache;
        this.#setAsideCache = false;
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
            ...(exited && (!fromChat || ended) ? { exited } : {}),
          });
          this.#specChanged?.();
          if (ended) this.#notify();
        }
        if (ended) {
          this.#startupClipboard = [];
          this.#startupClipboardBytes = 0;
          this.#coalescedClipboard = 0;
          // The exit callback already handled this session.
          this.#settleOpened?.(undefined);
          return undefined;
        }
        if (trial) {
          this.#folderTrial = undefined;
          this.#setSpec(trial.spec);
          trial.confirmed();
          this.#specChanged?.();
        }
        this.#lastAttachedTmuxPane = opened.tmuxPane;
        this.#session = opened;
        if (this.#screenGap && !this.#screenReplay) this.#requestScreen();
        if (OUTPUT_KINDS.has(this.#spec.kind)) {
          const size = this.#sentSize ?? { cols: this.terminal.cols, rows: this.terminal.rows };
          this.#watchOutputs?.(opened.id, size);
        }
        void this.#drainClipboard(opened.id);
        this.#settleOpened?.(opened);
        // A new client: the link counts as down only from here on.
        this.#linkWasDown = false;
        this.#watchLink();
        if (this.#afterLoss) {
          this.terminal.write("\u001b[2m[connected again]\u001b[0m\r\n");
          this.#afterLoss = false;
        }
        if (this.#staleScreen && this.#ptyAttach && this.#unmarked) {
          // Attached again by a client that marks no first screen and
          // cannot be asked to: nothing says when its screen is complete.
          // The cached screen stays, input stays locked and the output stays
          // held until the person shows the live session
          // (`showLiveSession`), which stays read only.
          this.#held = held;
          this.#showCached();
        } else if (this.#staleScreen && this.#ptyAttach && setAside) {
          // Attached again by a client with no first screen to wait for, or
          // the person set the cached screen aside: it goes to the
          // scrollback, and the screen shows the session's own output alone.
          // Input stays locked until the mark. The output stays held until
          // the streams before this one are parsed, so none of theirs lands
          // after the cached screen went.
          this.#cacheAside = true;
          this.#held = held;
          this.#asidePending = () => {
            this.#asidePending = undefined;
            if (!current()) return;
            const waiting = this.#held ?? [];
            this.#held = undefined;
            this.#setCacheAside(() => {
              if (!current()) return;
              this.#asideShown = true;
              this.#waitForMark();
              this.#showCached();
            });
            for (const data of waiting) this.#write(data);
          };
          this.#showCached();
          if (this.#onlyCurrentOutput()) this.#asidePending();
        } else if (this.#staleScreen) {
          // Attached again: the Cached bar and the lock stay until the
          // session's own screen is in.
          for (const data of held) this.#write(data);
          if (this.#cachedSince !== undefined || this.#status.kind === "cached") this.#showCached();
          else this.#setStatus({ kind: "running" });
          this.#maybeFresh();
          if (this.#staleScreen && this.#ptyAttach) {
            // A client that marks no first screen is asked at once; a marked
            // one only once its mark is overdue.
            if (this.#markless) this.#startChecks();
            else this.#waitForMark();
          }
        } else {
          this.#setStatus({ kind: "running" });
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
        this.#held = undefined;
        this.#setAsideCache = false;
        this.#startupClipboard = [];
        this.#startupClipboardBytes = 0;
        this.#coalescedClipboard = 0;
        this.#settleOpened?.(undefined);
        // Questions the connect left unanswered no longer matter.
        for (const pending of this.#prompts.splice(0)) pending.resolve(CANCEL);
        const code = error instanceof SessionCommandError ? error.code : undefined;
        const errorClass = error instanceof SessionCommandError ? error.errorClass : undefined;
        const message = errorMessage(error);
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

  /** Keep the screen and close terminal modes and pending work from the old stream. */
  #lost(): void {
    this.terminal.write(`${plainModes(this.terminal)}\r\n\u001b[2m[connection lost]\u001b[0m\r\n`);
    this.#clearPasteQueue();
    this.#clipboardBlocked = undefined;
    this.#closeCompletion();
    this.#input.clear();
    const now = Date.now();
    if (this.#savedLinkHost) {
      this.#watchLink();
      if (!linkIsUp(this.#link)) this.#linkWasDown = true;
      this.lockUntilFreshScreen();
      this.#cachedSince = now;
      this.#setStatus({ kind: "cached", since: now, link: this.#link, error: this.#linkError });
      // The link may have gone down and come back before this loss arrived.
      if (this.#link) this.#linkChanged(this.#link);
      return;
    }
    this.#afterLoss = true;
    if (this.#spec.kind === "plain-agent") {
      this.#setStatus({
        kind: "failed",
        message: `The connection to ${this.#spec.hostLabel} was lost. The agent may still be running there; Tauminus cannot confirm that it ended.`,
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
          this.#ackDiscarded(replay.bytes);
          this.#requestScreen();
        }
      } else if (frame instanceof Uint8Array) this.#ackDiscarded(frame.byteLength);
      return;
    }
    if (this.#held) {
      this.#held.push(frame);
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
    // An empty chunk is the backend's mark that the session's first screen
    // is complete in what came before it (a tmux pane's redraw).
    if (data.byteLength === 0) {
      this.#drawnAt ??= this.#sessionWritten;
      this.#checkDrawn();
      return;
    }
    if (this.#awaitingAgentResponse) {
      this.agentResponded = true;
      this.#awaitingAgentResponse = false;
    }
    this.#sessionWritten += data.byteLength;
    this.#lastInteractionAt = Date.now();
    if (this.#controlPane) {
      // A query may straddle two chunks: the end of the last goes first.
      const seen = new Uint8Array(this.#queryTail.length + data.length);
      seen.set(this.#queryTail);
      seen.set(data, this.#queryTail.length);
      this.#cursorQueries += cursorQueries(seen);
      this.#queryTail = seen.slice(Math.max(0, seen.length - 3));
    }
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
    const epoch = this.#openEpoch;
    const bytes = this.#unacknowledged;
    this.#unacknowledged = 0;
    this.#ackInFlight = true;
    session.acknowledge(bytes).then(
      () => {
        if (epoch !== this.#openEpoch) return;
        this.#ackInFlight = false;
        this.#flushAcknowledgements();
      },
      (error: unknown) => {
        if (epoch !== this.#openEpoch) return;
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
    webgl?.dispose();
  }

  /** Resize events arrive in bursts while a window is dragged; apply one per frame. */
  #fitGrid(): void {
    // A shared PTY resizes its screen at the writer's ordered acknowledgement.
    if (this.#orderedGrid && (this.#session || this.#opening)) return;
    if (this.#desktopControl?.local === false) {
      if (this.#watchSize) this.terminal.resize(this.#watchSize.cols, this.#watchSize.rows);
    } else this.#fit.fit();
  }

  #scheduleFit(): void {
    cancelAnimationFrame(this.#frame);
    this.#frame = requestAnimationFrame(() => {
      const proposed = this.#fit.proposeDimensions();
      if (!proposed) return;
      if (proposed.cols !== this.terminal.cols || proposed.rows !== this.terminal.rows) {
        this.#fitGrid();
      }
      this.#resizeSession();
    });
  }

  /** Tells the session the grid size, once per change. */
  #resizeSession(): void {
    if (this.#screenGap) return;
    const session = this.#session;
    const { cols, rows } =
      this.#orderedGrid && this.#host
        ? (this.#fit.proposeDimensions() ?? this.terminal)
        : this.terminal;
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
    if (status.kind === "failed" || status.kind === "exited") this.#handoffReplies = undefined;
    // A session that opens again, as Start new agent does, is awake.
    if (status.kind === "starting" || status.kind === "running") this.#sleeping = false;
    if (status.kind !== "running") {
      this.#accepting = undefined;
      this.#clearGhost();
      this.#suggestCache = undefined;
    }
    this.terminal.options.disableStdin = this.#emulatorLocked;
    // A recording ends with the session it records.
    if (status.kind !== "running") {
      this.#recording = undefined;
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

/**
 * A shell mark names a cell. xterm tracks the first row of a wrapped
 * line through reflow, but the row containing the mark can disappear.
 * Keep both that distance in cells and a marker on the cell's current
 * row. The latter survives when only the start of a prompt is trimmed.
 */
function markBlockCell(term: Terminal, edge: "start" | "end"): LineMarker | undefined {
  const buffer = term.buffer.active;
  const row = buffer.baseY + buffer.cursorY;
  const x = buffer.cursorX;
  const initial = term.registerMarker(0);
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
  const start = first === row ? initial : term.registerMarker(first - row);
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
  const feed = term.onLineFeed(() => {
    if (term.buffer.active.type !== "normal") return;
    feed.dispose();
    // A hard break in the same write arrives before onWriteParsed.
    followWrap();
    if (physical.isDisposed) return;
    const next = buffer.baseY + buffer.cursorY;
    const cells = cellsUntil(physical.line, next);
    if (cells === undefined || cells < column) return;
    const after = term.registerMarker(0);
    if (after) tail = { after, cells: cells - column };
  });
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
