// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Channel, invoke } from "@tauri-apps/api/core";

import {
  type AgentKeyView,
  type AgentStartView,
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
  commands,
} from "./bindings.ts";

export type {
  AnswerSpec,
  EndpointSpec,
  ErrorCode,
  ForegroundAgentView,
  ForegroundView,
  GridSize,
  LocalShellView,
  ObservedAgentChangeView,
  ObservedAgentEventView,
  ObservedAgentSnapshotView,
  ObservedAgentView,
  ObserverCapabilityView,
  PaneDetectorView,
  PromptKind,
};

/** Marks the quiet benchmark channel at native dispatch, outside the measured scenario. */
export async function calibrateBenchmarkEcho(id: number, channel: number, sequence: number) {
  const before = performance.timeOrigin + performance.now();
  try {
    await invoke(
      "session_acknowledge",
      { id, bytes: 0 },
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

export interface SessionEvents {
  /** Called with each batch of terminal output, in order. */
  onOutput(data: Uint8Array, messageIndex?: number): void;
  /**
   * Called once when the session ends. `lost` says the connection went
   * away first: the remote shell may still be there to connect to again.
   */
  onExit(exitCode: number | null, lost?: boolean, outputBytes?: number): void;
  /** This desktop's host-verified right to write and resize this session. */
  onGrid?: (size: GridSize) => void;
  onScreenGap?: () => void;
  onScreenSnapshot?: (size: GridSize, contents: string, utf8Prefix: number[]) => void;
  onControl?: (local: boolean, revision: number, size?: GridSize) => void;
  /** Called for each question an SSH connect raises. Without it, every prompt is declined. */
  onPrompt?: PromptHandler;
  /** Stops a pending saved-host open. An opened session is closed separately. */
  signal?: AbortSignal;
}

export interface TerminalSession {
  readonly agentKey?: AgentKeyView;
  readonly conversation?: ConversationSpec;
  readonly id: number;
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

/** Opens terminal sessions. Components depend on this, never on Tauri. */
export interface SessionClient {
  open(spec: SessionSpec, size: GridSize, events: SessionEvents): Promise<TerminalSession>;
  /** The shells a terminal on This computer may start, the default first. */
  localShells?(): Promise<LocalShellView[]>;
}

type CommandResult<T> = Promise<
  { status: "ok"; data: T } | { status: "error"; error: CommandError }
>;

type OpenedSession = Pick<TerminalSession, "id" | "agentKey" | "conversation">;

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

export const tauriSessions: SessionClient = {
  async open(spec, size, events) {
    if (spec.kind === "unavailable") {
      throw new SessionCommandError({ code: "not_found", message: spec.message });
    }
    events.onGrid?.(size);
    let benchmarkChannel: number | undefined;
    let ended = false;
    const channels = () => {
      const output = new Channel<
        | ArrayBuffer
        | GridSize
        | { screenGap: true }
        | { screenSnapshot: string; size: GridSize; utf8Prefix: number[] }
      >();
      const benchmark = import.meta.env.VITE_TAUMINUS_BENCH === "1" && spec.kind === "local";
      if (benchmark) benchmarkChannel = output.id;
      let index = 0;
      output.onmessage = (frame) => {
        const sequence = index++;
        if (frame instanceof ArrayBuffer)
          events.onOutput(new Uint8Array(frame), benchmark ? sequence : undefined);
        else if ("screenSnapshot" in frame)
          events.onScreenSnapshot?.(frame.size, frame.screenSnapshot, frame.utf8Prefix);
        else if ("screenGap" in frame) events.onScreenGap?.();
        else events.onGrid?.(frame);
      };
      const exit = new Channel<SessionExit>();
      exit.onmessage = (event) => {
        ended = true;
        events.onExit(event.exitCode, event.lost, event.outputBytes);
      };
      return [output, exit] as const;
    };
    const prompts = () => promptChannel(events.onPrompt);
    let opening: CommandResult<number | OpenedSession>;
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
    const session = typeof opened === "number" ? { id: opened } : opened;
    const { id } = session;
    if (events.signal?.aborted && (spec.kind === "plain-agent" || spec.kind === "host")) {
      await commands.sessionClose(id).catch(openCleanupFailed);
      throw openCancelled();
    }
    const report = events.onControl;
    if (report && !ended) {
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
        if (!(error instanceof SessionCommandError && error.code === "not_found")) {
          await commands.sessionClose(id).catch(openCleanupFailed);
          throw error;
        }
      }
    }
    return {
      ...session,
      recoverScreen: () => done(commands.sessionRecoverScreen(id)),
      takeControl: (revision) => done(commands.sessionTakeControl(id, revision)),
      ...(benchmarkChannel === undefined ? {} : { benchmarkChannel }),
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
      acknowledge: (bytes) => done(commands.sessionAcknowledge(id, bytes)),
      close: () => done(commands.sessionClose(id)),
      foreground: () => unwrap(commands.sessionForeground(id)),
      // A local PTY has no saved host login to offer.
      ...(spec.kind === "local"
        ? {}
        : {
            fillOffer: () => unwrap(commands.sessionFillOffer(id)),
            fillPassword: (seen: number) => done(commands.sessionFillPassword(id, seen)),
          }),
    };
  },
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
  detector(sessionId: number): Promise<PaneDetectorView | null>;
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
