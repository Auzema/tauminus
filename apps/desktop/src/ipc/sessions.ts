// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Channel, invoke } from "@tauri-apps/api/core";

import {
  type AgentKeyView,
  type AgentStartView,
  type AttachedSessionView,
  type ConversationSpec,
  type AnswerSpec,
  type AgentInputGateView,
  type AgentInputConfirmationView,
  type AgentInputGuardView,
  type CommandError,
  type EndpointSpec,
  type ErrorClassView,
  type ErrorCode,
  type ForegroundAgentView,
  type ForegroundView,
  type GridSize,
  type HostTerminalsView,
  type KeptReleasesView,
  type KeptRenewedView,
  type LiveSessionView,
  type SessionKindView,
  type LocalShellView,
  type ObservedAgentChangeView,
  type ObservedAgentEventView,
  type ObservedAgentSnapshotView,
  type ObservedAgentView,
  type ObserverCapabilityView,
  type PaneDetectorView,
  type PaneLaunchSpec,
  type PromptKind,
  type PromptRequest,
  type SessionExit,
  type SshTargetSpec,
  type SerialSpec,
  type ShellMarkView,
  type ShellStateView,
  commands,
} from "./bindings.ts";

export type {
  AnswerSpec,
  EndpointSpec,
  ErrorCode,
  ForegroundAgentView,
  ForegroundView,
  GridSize,
  HostTerminalsView,
  KeptReleasesView,
  KeptRenewedView,
  LiveSessionView,
  LocalShellView,
  ObservedAgentChangeView,
  ObservedAgentEventView,
  ObservedAgentSnapshotView,
  ObservedAgentView,
  ObserverCapabilityView,
  PaneDetectorView,
  PromptKind,
  ShellMarkView,
  ShellStateView,
};

/** The view a session is opened with; each later attach has a higher number. */
const FIRST_VIEW = 1;

/** Marks the quiet benchmark channel at native dispatch, outside the measured scenario. */
export async function calibrateBenchmarkEcho(id: string, channel: number, sequence: number) {
  const before = performance.timeOrigin + performance.now();
  try {
    await invoke(
      "session_acknowledge",
      { id, view: FIRST_VIEW, bytes: 0 },
      {
        headers: { "x-tauminus-bench-output": `${channel}/${sequence}` },
      },
    );
  } catch {
    return null;
  }
  return { channel, sequence, before, after: performance.timeOrigin + performance.now() };
}

/**
 * What a session runs: a shell of This computer in a project's folder, or a
 * saved host. A saved host connects by id, so its settings, including a
 * ProxyCommand, come from the store and never from the view; `target` is
 * for showing where it goes.
 */
export type SessionSpec =
  | {
      kind: "plain-agent";
      /** The agent's name. */
      label: string;
      hostId: string | null;
      /** The host's name, This computer for a local agent. */
      hostLabel: string;
      project?: string;
      folder?: string;
      taskCheckout?: NonNullable<AgentStartView["taskCheckout"]>;
      hasRequest?: () => boolean;
      takeRequest?: () => AgentStartView | undefined;
      key?: AgentKeyView;
      conversation?: ConversationSpec;
      /** The agent's own terminal reported an exit before the workspace was saved. */
      exited?: boolean;
    }

  /**
   * `project` is a project of This computer; `home` is Home. `shell` is the
   * path of a shell `localShells` listed, for this session only; absent, the
   * default shell. It is not kept: a restored pane starts the default.
   */
  | { kind: "local"; project: string; shell?: string; folder?: string }
  | {
      kind: "host";
      hostId: string;
      label: string;
      target: SshTargetSpec | null;
      plain?: boolean;
      project?: string;
      folder?: string;
      /** A restored project shell must actually enter its saved directory. */
      restoreProjectFolder?: boolean;
    }
  /** A saved Telnet host: clear text, no host key, no prompts. */
  | { kind: "telnet"; hostId: string; label: string }
  /** A saved host signed in to over SSH, its terminal carried by Mosh. */
  | { kind: "mosh"; hostId: string; label: string }
  /** A serial port and its line settings. */
  | { kind: "serial"; port: SerialSpec }
  /**
   * A restored pane that opens nothing: its connection was typed in and
   * not kept, its saved host is gone, or it did not read. Opening it fails
   * with `message`; `saved` is what the workspace keeps for it.
   */
  | { kind: "unavailable"; label: string; message: string; saved: PaneLaunchSpec };

/** Asks the user during a connect. Must settle: answer `cancel` rather than hang. */
/**
 * Answers a question an SSH connect raised. `withdrawn` aborts when the
 * backend no longer asks it (a security key answered, the connect gave
 * up): the view hides it, and its answer goes nowhere.
 */
export type PromptHandler = (prompt: PromptKind, withdrawn?: AbortSignal) => Promise<AnswerSpec>;

/**
 * A connect's prompt channel: each question goes to `ask`, its answer
 * back to the backend, and a `withdrawn` message aborts the one it names.
 * O(1) per message.
 */
export function promptChannel(ask: PromptHandler | undefined): Channel<PromptRequest> {
  const channel = new Channel<PromptRequest>();
  const open = new Map<number, AbortController>();
  channel.onmessage = ({ id, prompt }) => {
    if (prompt.kind === "withdrawn") {
      open.get(id)?.abort();
      open.delete(id);
      return;
    }
    const withdrawn = new AbortController();
    open.set(id, withdrawn);
    (ask ?? (async () => CANCEL))(prompt, withdrawn.signal)
      .catch(() => CANCEL)
      .then(async (answer) => {
        if (withdrawn.signal.aborted) return;
        open.delete(id);
        await commands.sshPromptReply(id, answer);
      })
      .catch((error: unknown) => console.warn("prompt reply failed", error));
  };
  return channel;
}

/** A failed session command, carrying the stable code from the backend. */
export class SessionCommandError extends Error {
  readonly code: ErrorCode;
  /** For a failed connect, its class of spec 4.3, which the code alone does not tell. */
  readonly errorClass: ErrorClassView | undefined;

  constructor(error: CommandError) {
    super(error.message);
    this.name = "SessionCommandError";
    this.code = error.code;
    this.errorClass = error.class ?? undefined;
  }
}

/** Scrollback, written before the screen it belongs to. */
export interface ScreenAbove {
  readonly rows: string;
  /** It is all there is. Otherwise it goes on from what the terminal has. */
  readonly fresh: boolean;
  /**
   * Set when the terminal missed nothing and only gets its scrollback: where
   * the shell's marks are on the screen that comes with it.
   */
  readonly shell?: ShellStateView | null;
}

/** What a view that attaches to a running or ended session starts from. */
export interface AttachedState {
  readonly size: GridSize;
  /** Bytes the session had printed: output goes on from here. */
  readonly at: number;
  /** The title, the folder and the shell's marks, which a checkpoint does not draw. */
  readonly shell: ShellStateView;
  /** The input epoch the view before had reached. */
  readonly inputEpoch: number;
}

export interface SessionEvents {
  /** Called once by `attach`, before any output of the session. */
  onAttached?(state: AttachedState): void;
  /**
   * Called with each batch of terminal output, in order. `at` is the offset
   * of its first byte in all the session printed.
   */
  onOutput(data: Uint8Array, messageIndex?: number, at?: number): void;
  /**
   * Called once when the session ends. `lost` says the connection went
   * away first: the remote shell may still be there to connect to again.
   */
  onExit(exitCode: number | null, lost?: boolean, outputBytes?: number): void;
  /** This desktop's host-verified right to write and resize this session. */
  onGrid?: (size: GridSize) => void;
  onScreenGap?: () => void;
  /**
   * Something else answers what the program asks the terminal, so this view
   * must not. Called before any output.
   */
  onAnswered?: () => void;
  /** The host of a session that goes on there cannot be reached, or can be again. */
  onAway?: (away: boolean) => void;
  /** A checkpoint: the screen as `at` bytes of output left it. */
  onScreenSnapshot?: (
    size: GridSize,
    contents: string,
    utf8Prefix: number[],
    at?: number,
    above?: ScreenAbove,
  ) => void;
  onControl?: (local: boolean, revision: number, size?: GridSize) => void;
  /** Called for each question an SSH connect raises. Without it, every prompt is declined. */
  onPrompt?: PromptHandler;
  /** Stops a pending saved-host open. An opened session is closed separately. */
  signal?: AbortSignal;
}

export interface TerminalSession {
  readonly agentKey?: AgentKeyView;
  readonly conversation?: ConversationSpec;
  /** Names the session for as long as it lives, on every page. Never used again. */
  readonly id: string;
  /** Raw output callback used to correlate the native terminal benchmark. */
  readonly benchmarkChannel?: number;
  recoverScreen?(): Promise<void>;
  takeControl?(revision: number): Promise<void>;
  write(data: string): Promise<void>;
  /** Validates the reported agent question again at the receiving writer. */
  answerQuestion?(key: AgentKeyView, revision: string, hotkey: string): Promise<void>;
  /**
   * Checks the current prompt and admits automatic input in one native
   * operation. It is sent only if its transport takes it at once and each
   * of `guards` still holds there; a `busy` refusal sent nothing, and the
   * caller checks its target again before it retries.
   */
  writeAutomatic?(
    data: string,
    confirmed: AgentInputConfirmationView | null,
    guards: readonly AgentInputGuardView[],
  ): Promise<AgentInputGateView>;
  /**
   * Checks the current agent status for an explicit user send and admits the
   * write in one native operation if its transport takes it at once and each
   * of `guards` still holds there.
   */
  writeUserSend?(
    data: string,
    guards: readonly AgentInputGuardView[],
    confirmed?: AgentInputConfirmationView,
    offerConfirmation?: boolean,
  ): Promise<AgentInputGateView>;
  /**
   * The pane's input epoch is now `epoch`: a write decided at an older one
   * is refused where its transport takes it.
   */
  inputChanged?(epoch: number): void | Promise<void>;
  /** Bytes that are not valid UTF-8, such as legacy mouse reports. */
  writeBytes(data: Uint8Array): Promise<void>;
  resize(size: GridSize): Promise<void>;
  /** Reports output bytes the terminal has parsed, so the backend can resume. */
  acknowledge(bytes: number): Promise<void>;
  close(): Promise<void>;
  /** Local foreground activity and an optional recognized agent identifier. */
  foreground?(): Promise<ForegroundView>;
  /**
   * Whether the session's saved host has a login password the vault may
   * type, and the identity's name (`null` while the vault is locked);
   * `null` when it has none. Sessions without a saved host lack it.
   */
  fillOffer?(): Promise<{ identity: string | null; login: string } | null>;
  /**
   * Types that password, without Enter, if the session showed nothing
   * past the `seen` bytes of output the view has parsed (else it fails
   * as `cancelled`). The view never sees the password.
   */
  fillPassword?(seen: number): Promise<void>;
}

/** What runs in a pane of `spec`, `null` when it does not say. */
export function sessionKind(spec: SessionSpec): SessionKindView | null {
  switch (spec.kind) {
    case "local":
    case "telnet":
    case "serial":
    case "mosh":
      return spec.kind;
    case "host":
      return "ssh";
    case "plain-agent":
      return spec.hostId === null ? "local" : "ssh";
    case "unavailable":
    default:
      return null;
  }
}

/** Opens terminal sessions. Components depend on this, never on Tauri. */
export interface SessionClient {
  open(spec: SessionSpec, size: GridSize, events: SessionEvents): Promise<TerminalSession>;
  /**
   * Shows the session `id`, which runs already or ended unwatched: a
   * checkpoint of its screen, then its output from there. The view before
   * hears nothing more. Fails with `not_found` when there is no such
   * session, and with `unavailable` while nobody can tell which of its `kind`
   * run. Never starts one.
   */
  attach?(
    id: string,
    events: SessionEvents,
    kind: SessionKindView | null,
  ): Promise<TerminalSession>;
  /** The sessions `attach` takes. */
  list?(): Promise<LiveSessionView[]>;
  /** Whether terminals on a host go on without the app, `null` while that is not known. */
  hostTerminals?(host: string): Promise<HostTerminalsView | null>;
  /** The helper releases that keep the terminals of a host, `null` for This computer. */
  keptReleases?(host: string | null): Promise<KeptReleasesView>;
  /** Has the older of them go on with this app's release while their programs run. */
  keptRenew?(host: string | null): Promise<KeptRenewedView>;
  /** Ends a session no view shows. */
  end?(id: string): Promise<void>;
  /** The shells a terminal on This computer may start, the default first. */
  localShells?(): Promise<LocalShellView[]>;
}

type CommandResult<T> = Promise<
  { status: "ok"; data: T } | { status: "error"; error: CommandError }
>;

type OpenedSession = Pick<TerminalSession, "id" | "agentKey" | "conversation">;

type OutputFrame =
  | ArrayBuffer
  | GridSize
  | { screenGap: true }
  | { answered: true }
  | { away: boolean }
  | {
      screenSnapshot: string;
      at: number;
      size: GridSize;
      utf8Prefix: number[];
      above?: ScreenAbove | null;
    };

/** Bytes before the output in a frame: the offset of its first byte, little-endian. */
const FRAME_HEADER = 8;

/** The offset and the bytes of one output frame, without a copy. O(1). */
function readOutputFrame(frame: ArrayBuffer): { at: number; data: Uint8Array } {
  const header = new DataView(frame, 0, FRAME_HEADER);
  return {
    // Exact up to 2^53 bytes.
    at: header.getUint32(0, true) + header.getUint32(4, true) * 2 ** 32,
    data: new Uint8Array(frame, FRAME_HEADER),
  };
}

async function unwrap<T>(result: CommandResult<T>): Promise<T> {
  const outcome = await result;
  if (outcome.status === "error") {
    throw new SessionCommandError(outcome.error);
  }
  return outcome.data;
}

async function done(result: CommandResult<null>): Promise<void> {
  await unwrap(result);
}

const CANCEL: AnswerSpec = { kind: "cancel" };

function openCancelled(): SessionCommandError {
  return new SessionCommandError({ code: "cancelled", message: "Connection cancelled" });
}

function openCleanupFailed(error: unknown): void {
  console.warn("connection cleanup failed", error);
}

async function withHostOpen<T>(
  hostId: string,
  signal: AbortSignal | undefined,
  open: (attempt: number) => CommandResult<T>,
): CommandResult<T> {
  if (signal?.aborted) throw openCancelled();
  const attempt = await unwrap(commands.hostOpenBegin(hostId));
  const cancel = () => commands.hostOpenCancel(attempt).catch(openCleanupFailed);
  if (signal?.aborted) {
    await cancel();
    throw openCancelled();
  }
  const abort = () => void cancel();
  signal?.addEventListener("abort", abort, { once: true });
  try {
    return await open(attempt);
  } catch (error) {
    // The IPC call can fail before the backend claims this ticket.
    await cancel();
    throw error;
  } finally {
    signal?.removeEventListener("abort", abort);
  }
}

interface SessionStream {
  readonly channels: readonly [Channel<OutputFrame>, Channel<SessionExit>];
  readonly ended: () => boolean;
  /** Hands on what was held, in order, and everything after it at once. */
  release(): void;
  /** Hands on nothing, now or later. */
  drop(): void;
}

/** The channels a session reports on, read into `events`; held back at first if `held`. */
function sessionStream(events: SessionEvents, benchmark: boolean, held = false): SessionStream {
  const output = new Channel<OutputFrame>();
  const exit = new Channel<SessionExit>();
  let ended = false;
  let waiting: (() => void)[] | undefined = held ? [] : undefined;
  let dropped = false;
  const pass = (one: () => void) => {
    if (dropped) return;
    if (waiting) waiting.push(one);
    else one();
  };
  let checkpoints = 0;
  /** An exit that came before a checkpoint sent ahead of it. */
  let owed: SessionExit | undefined;
  const report = (event: SessionExit) => {
    owed = checkpoints < event.checkpoints ? event : undefined;
    if (!owed) events.onExit(event.exitCode, event.lost, event.outputBytes);
  };
  let index = 0;
  const show = (frame: OutputFrame) => {
    const sequence = index++;
    if (frame instanceof ArrayBuffer) {
      const { at, data } = readOutputFrame(frame);
      events.onOutput(data, benchmark ? sequence : undefined, at);
    } else if ("screenSnapshot" in frame) {
      checkpoints += 1;
      events.onScreenSnapshot?.(
        frame.size,
        frame.screenSnapshot,
        frame.utf8Prefix,
        frame.at,
        frame.above ?? undefined,
      );
      if (owed) report(owed);
    } else if ("screenGap" in frame) events.onScreenGap?.();
    else if ("answered" in frame) events.onAnswered?.();
    else if ("away" in frame) events.onAway?.(frame.away);
    else events.onGrid?.(frame);
  };
  output.onmessage = (frame) => pass(() => show(frame));
  exit.onmessage = (event) => {
    ended = true;
    pass(() => report(event));
  };
  return {
    channels: [output, exit],
    ended: () => ended,
    release: () => {
      const kept = waiting ?? [];
      waiting = undefined;
      for (const one of kept) one();
    },
    drop: () => {
      dropped = true;
      waiting = undefined;
    },
  };
}

/** Reports who may write to the session, from now on. */
async function watchControl(
  id: string,
  events: SessionEvents,
  stream: SessionStream,
): Promise<void> {
  const report = events.onControl;
  if (!report || stream.ended()) return;
  const changes = new Channel<[boolean, number, GridSize]>();
  let streamed = false;
  changes.onmessage = ([local, revision, grid]) => {
    streamed = true;
    report(local, revision, grid);
  };
  try {
    const [local, revision, grid] = await unwrap(commands.sessionWatchControl(id, changes));
    if (!streamed) report(local, revision, grid);
  } catch (error) {
    // A short-lived command can exit between open and watch registration.
    if (!(error instanceof SessionCommandError && error.code === "not_found")) throw error;
  }
}

/** The conversation an agent on `key`'s host is in. */
function conversationOf(key: AgentKeyView, cli: string, id: string): ConversationSpec {
  return { id, cli, hostId: key.hostId };
}

/** What the view `view` of the session does through the backend. */
function sessionOf(opened: OpenedSession, view: number, fills: boolean): TerminalSession {
  const { id } = opened;
  return {
    ...opened,
    recoverScreen: () => done(commands.sessionRecoverScreen(id)),
    takeControl: (revision) => done(commands.sessionTakeControl(id, revision)),
    write: (data) => done(commands.sessionWrite(id, data)),
    answerQuestion: (key, revision, hotkey) =>
      done(commands.agentAnswer(key, id, revision, hotkey)),
    writeAutomatic: (data, confirmed, guards) =>
      unwrap(commands.agentWriteInput(id, data, confirmed, [...guards])),
    writeUserSend: (data, guards, confirmed, offerConfirmation) =>
      unwrap(
        commands.agentWriteUserSend(
          id,
          data,
          [...guards],
          confirmed ?? null,
          offerConfirmation ?? null,
        ),
      ),
    inputChanged: (epoch) => commands.agentInputChanged(id, epoch),
    writeBytes: (data) => done(commands.sessionWriteBytes(id, [...data])),
    resize: (next) => done(commands.sessionResize(id, next)),
    acknowledge: (bytes) => done(commands.sessionAcknowledge(id, view, bytes)),
    close: () => done(commands.sessionClose(id)),
    foreground: () => unwrap(commands.sessionForeground(id)),
    ...(fills
      ? {
          fillOffer: () => unwrap(commands.sessionFillOffer(id)),
          fillPassword: (seen: number) => done(commands.sessionFillPassword(id, seen)),
        }
      : {}),
  };
}

export const tauriSessions: SessionClient = {
  async open(spec, size, events) {
    if (spec.kind === "unavailable") {
      throw new SessionCommandError({ code: "not_found", message: spec.message });
    }
    events.onGrid?.(size);
    const benchmark = import.meta.env.VITE_TAUMINUS_BENCH === "1" && spec.kind === "local";
    const stream = sessionStream(events, benchmark);
    const channels = () => stream.channels;
    const prompts = () => promptChannel(events.onPrompt);
    let opening: CommandResult<string | OpenedSession>;
    if (spec.kind === "plain-agent") {
      const request = spec.takeRequest?.();
      if (!request) throw new Error("Start this agent again from New tab.");
      opening = commands.agentOpenPlain(request, size, ...channels()).then((result) => {
        if (result.status === "error") return result;
        const { session: id, key: agentKey, conversation } = result.data;
        return {
          status: "ok",
          data: {
            id,
            agentKey,
            ...(conversation
              ? { conversation: { id: conversation, cli: request.cli, hostId: request.hostId } }
              : {}),
          },
        };
      });
    } else if (spec.kind === "local") {
      opening = commands.sessionOpen(
        spec.project,
        size,
        spec.shell ?? null,
        spec.folder ?? null,
        ...channels(),
      );
    } else if (spec.kind === "telnet") {
      opening = commands.telnetConnect(spec.hostId, size, ...channels());
    } else if (spec.kind === "serial") {
      opening = commands.serialOpen(spec.port, ...channels());
    } else if (spec.kind === "mosh") {
      opening = commands.moshConnect(spec.hostId, size, ...channels(), prompts());
    } else {
      opening = withHostOpen(spec.hostId, events.signal, (attempt) =>
        commands.hostConnect(
          spec.hostId,
          attempt,
          spec.plain ?? null,
          size,
          spec.project ?? null,
          spec.folder !== undefined
            ? { kind: "path", path: spec.folder }
            : spec.restoreProjectFolder
              ? { kind: "project" }
              : null,
          ...channels(),
          prompts(),
        ),
      );
    }
    const opened = await unwrap(opening);
    const session = typeof opened === "string" ? { id: opened } : opened;
    if (events.signal?.aborted && (spec.kind === "plain-agent" || spec.kind === "host")) {
      await commands.sessionClose(session.id).catch(openCleanupFailed);
      throw openCancelled();
    }
    try {
      await watchControl(session.id, events, stream);
    } catch (error) {
      await commands.sessionClose(session.id).catch(openCleanupFailed);
      throw error;
    }
    return {
      // A local PTY has no saved host login to offer.
      ...sessionOf(session, FIRST_VIEW, spec.kind !== "local"),
      ...(benchmark ? { benchmarkChannel: stream.channels[0].id } : {}),
    };
  },
  async attach(id, events, kind) {
    const stream = sessionStream(events, false, true);
    let attached: AttachedSessionView;
    try {
      attached = await unwrap(commands.sessionAttach(id, kind, ...stream.channels));
      // The checkpoint can come before the reply that says what it is of.
      events.onGrid?.(attached.size);
      events.onAttached?.({
        size: attached.size,
        at: attached.at,
        shell: attached.shell,
        inputEpoch: attached.inputEpoch,
      });
    } catch (error) {
      stream.drop();
      throw error;
    }
    stream.release();
    // A failure here leaves the session running for another attempt: only the
    // tab that shows it may end it.
    await watchControl(id, events, stream);
    const { agent } = attached;
    return sessionOf(
      {
        id,
        ...(agent ? { agentKey: agent.key } : {}),
        ...(agent?.conversation && agent.cli
          ? { conversation: conversationOf(agent.key, agent.cli, agent.conversation) }
          : {}),
      },
      attached.view,
      attached.kind !== "local",
    );
  },
  list: () => unwrap(commands.sessionList()),
  hostTerminals: (host) => commands.hostTerminalsOutlive(host),
  keptReleases: (host) => unwrap(commands.keptReleases(host)),
  keptRenew: (host) => unwrap(commands.keptRenew(host)),
  end: (id) => done(commands.sessionClose(id)),
  localShells: () => unwrap(commands.localShells()),
};

/**
 * Agent runs the passive observer found in ordinary terminals (ADR 0051).
 * Read only: an observed run reaches no managed action, control or grant.
 */
export interface ObservedSessionsClient {
  /**
   * Subscribes to numbered changes; resolves with the subscription's
   * number once it is live, so a snapshot taken after includes nothing the
   * subscription will not send.
   */
  watch(onEvent: (event: ObservedAgentEventView) => void): Promise<number>;
  snapshot(): Promise<ObservedAgentSnapshotView>;
  release(subscription: number): Promise<void>;
  /** Whether a host's runs can be observed; `null` is This computer. */
  capability(hostId: string | null): Promise<ObserverCapabilityView>;
  /** Which detector owns a session's pane; `null` before it attaches or after it ends. */
  detector(sessionId: string): Promise<PaneDetectorView | null>;
}

export const tauriObservedSessions: ObservedSessionsClient = {
  async watch(onEvent) {
    const channel = new Channel<ObservedAgentEventView>();
    channel.onmessage = onEvent;
    return unwrap(commands.observedAgentsWatch(channel));
  },
  snapshot: () => unwrap(commands.observedAgentsSnapshot()),
  release: (subscription) => commands.observedAgentsRelease(subscription),
  capability: (hostId) => unwrap(commands.observedAgentsCapability(hostId)),
  detector: (sessionId) => commands.observedAgentsDetector(sessionId),
};
