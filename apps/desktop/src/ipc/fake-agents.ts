// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// An in-memory Agents list for the e2e build and the unit tests. It keeps
// the rules of the backend that the view depends on: every start is a
// session of its own and two never merge, a lost link marks a host's rows
// stale and removes none, a host where nothing reports status lists its
// sessions as Unknown and says so, at most 64 sessions are attached at
// once, and the list streams every row first, then one change per update.

import {
  type AgentAttentionView,
  type AgentInputGateView,
  type AgentInputConfirmationView,
  type AgentKeyView,
  type AgentListEventView,
  type AgentRowView,
  type AgentsClient,
  type AgentStartResultView,
  type AgentStartView,
  type LaunchModeView,
  agentKeyId,
} from "./agents.ts";
import type { AgentCapabilitiesView, ErrorCode, HostFamilyView, SupportView } from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";
import { createFakeAgentSession } from "./fake-runtime.ts";
import { readSeed, type SeedAgentQuestion } from "./fake-seed.ts";
import type { TerminalSession } from "./sessions.ts";

/** Sessions attached at once, as the backend caps them. */
export const MAX_ATTACHED = 64;

/** What the backend says of a host where nothing reports status. */
export const NOTHING_TRACKED =
  "Nothing reports agent status on this host: the sessions Tauminus started or attached are listed, as Unknown";
export const HOOKS_TRACKED = "Hook events report status on this host";

const INSTANCE = "tmux:4242:1700000000";

function failure(code: ErrorCode, message: string): SessionCommandError {
  return new SessionCommandError({ code, message });
}

function skipUserSend(reason: string): AgentInputGateView {
  return { kind: "skipped", reason, confirmation: null, busy: false };
}

function unavailable(reason: string): SupportView {
  return { state: "unavailable", reason };
}

function defaultCapabilities(family?: HostFamilyView): AgentCapabilitiesView[] {
  const available: SupportView = { state: "available" };
  const notMeasured = unavailable("not measured for this agent yet");
  const custom = unavailable("a custom command is not a known agent");
  const codexGuard: SupportView = family
    ? family === "posix"
      ? available
      : unavailable("Codex guarded launch is not supported on Windows hosts yet.")
    : { state: "limited", reason: "POSIX guarded hosts only; not measured on Windows hosts yet." };
  const claudeHook: SupportView = family
    ? family === "posix"
      ? available
      : unavailable("not measured on a Windows host yet")
    : { state: "limited", reason: "POSIX hosts only; not measured on a Windows host yet" };
  return [
    {
      id: "claude-code",
      name: "Claude Code",
      launch: available,
      guardedLaunch: unavailable(
        "Claude Code is unavailable on guarded hosts. A signal can interrupt its check, managed settings can disable its hooks, and an installed mod can override a denial.",
      ),
      status: family === "windows" ? "osc7501" : "hook",
      statusNote:
        family === "windows"
          ? "hooks on a Windows host are not measured yet, so OSC 7501 and screen rules report"
          : "hooks report on a POSIX host only, once the status hook is installed there; otherwise OSC 7501 and screen rules",
      structured: available,
      resume: available,
      preToolHook: claudeHook,
    },
    {
      id: "codex",
      name: "Codex",
      launch: available,
      guardedLaunch: codexGuard,
      status: "osc7501",
      statusNote:
        "Codex runs per-run hooks only with a flag that needs your yes for this host and folder",
      structured: available,
      resume: available,
      preToolHook: { state: "needsConsent", reason: "Codex per-run hooks require your consent." },
    },
    ...(
      [
        ["opencode", "OpenCode"],
        ["gemini-cli", "Gemini CLI"],
      ] as const
    ).map(([id, name]): AgentCapabilitiesView => ({
      id,
      name,
      launch: available,
      guardedLaunch: unavailable(name + " has no verified tool-call guard integration."),
      status: "process",
      statusNote: "no hook, status report or screen rule is known for this agent yet",
      structured: notMeasured,
      resume: notMeasured,
      preToolHook: notMeasured,
    })),
    {
      id: "custom",
      name: "Custom command",
      launch: available,
      guardedLaunch: unavailable("A custom command cannot enforce the host's guard policy."),
      status: "process",
      statusNote: "a custom command reports nothing but its process",
      structured: custom,
      resume: custom,
      preToolHook: custom,
    },
  ];
}

export class FakeAgents implements AgentsClient {
  hookEntries(): ReturnType<AgentsClient["hookEntries"]> {
    return Promise.resolve([]);
  }
  removeHook(): Promise<void> {
    return Promise.reject(new Error("No such hook entry"));
  }
  readonly #createSession: typeof createFakeAgentSession | undefined;
  constructor(createSession?: typeof createFakeAgentSession) {
    this.#createSession = createSession;
  }
  readonly #rows = new Map<string, AgentRowView>();
  readonly #sessions = new Map<number, AgentKeyView>();
  readonly #offers = new Map<number, AgentInputConfirmationView>();
  #nextOffer = 0;
  readonly #listeners = new Set<(event: AgentListEventView) => void>();
  /** Hosts whose hooks report; `null` is this computer. */
  readonly #hooks = new Set<string | null>();
  #next = 0;
  now = 1_700_000_000_000;
  /** Every start asked for, in order, and every cancel. */
  readonly starts: AgentStartView[] = [];
  readonly #orchestration = new Set<string>();
  readonly cancels: AgentKeyView[] = [];
  readonly #awaitingReport = new Set<string>();
  /** Every key this device was told it showed, in order. */
  readonly seenCalls: AgentKeyView[] = [];
  capabilityRows?: AgentCapabilitiesView[];
  readonly #hostModes = new Map<string | null, LaunchModeView>();
  readonly #guardedHosts = new Set<string>();
  /** Optional test hook for native full-access consent; defaults to approved. */
  confirmFullAccess: ((hostId: string | null) => boolean | Promise<boolean>) | undefined;

  gateInput(session?: number, confirmed?: AgentInputConfirmationView | null): AgentInputGateView {
    if (!confirmed || session === undefined) return { kind: "allowed" };
    const current = this.gateUserSend(session, true);
    const offer = current.kind === "skipped" ? current.confirmation : null;
    if (
      !offer ||
      offer.stamp !== confirmed.stamp ||
      agentKeyId(offer.key) !== agentKeyId(confirmed.key)
    ) {
      return {
        kind: "skipped",
        reason: "status changed since confirmation",
        confirmation: offer,
        busy: false,
      };
    }
    return { kind: "allowed" };
  }

  receiveUserSend(
    session: number,
    confirmed?: AgentInputConfirmationView,
    offerConfirmation = false,
  ): AgentInputGateView {
    if (!confirmed) return this.gateUserSend(session, offerConfirmation);
    const decision = this.gateInput(session, confirmed);
    if (decision.kind === "allowed") this.#offers.delete(session);
    return decision;
  }

  /** Associates a fake terminal session id with its agent record for user-send checks. */
  bindSession(session: number, key: AgentKeyView): void {
    this.#offers.delete(session);
    this.#sessions.set(session, key);
  }

  unbindSession(session: number): void {
    this.#offers.delete(session);
    this.#sessions.delete(session);
  }

  gateUserSend = (session: number, offerConfirmation = false): AgentInputGateView => {
    const key = this.#sessions.get(session);
    if (!key) return skipUserSend("the agent's status is unknown");
    const row = this.#rows.get(agentKeyId(key));
    if (!row) return skipUserSend("the terminal session is no longer open");

    // The broker reservation takes priority, then agent_gate::check_user_send applies.
    if (row.guardHeld) {
      this.#offers.delete(session);
      return skipUserSend("the agent is waiting for your input");
    }
    if (row.activity === "needsInput") {
      let confirmation: AgentInputConfirmationView | null = null;
      if (offerConfirmation && !row.stale && row.source && key.instance.startsWith("plain:")) {
        confirmation = this.#offers.get(session) ?? { key, stamp: String(++this.#nextOffer) };
        this.#offers.set(session, confirmation);
      }
      return {
        kind: "skipped",
        reason: "the agent is waiting for your input",
        confirmation,
        busy: false,
      };
    }
    if (row.stale) return skipUserSend("the agent's status may be out of date");
    if (row.activity === "starting") return skipUserSend("the agent has not confirmed it is ready");
    if (row.activity === "unknown") return skipUserSend("the agent's status is unknown");
    if (row.source === "hook" || row.source === "osc7501") return { kind: "allowed" };
    return skipUserSend("the agent's status is read from its screen only");
  };

  reset(): void {
    this.#rows.clear();
    this.#sessions.clear();
    this.#offers.clear();
    this.#listeners.clear();
    this.#hooks.clear();
    this.#next = 0;
    this.starts.length = 0;
    this.cancels.length = 0;
    this.#awaitingReport.clear();
    this.seenCalls.length = 0;
    this.#hostModes.clear();
    this.#guardedHosts.clear();
    this.confirmFullAccess = undefined;
  }

  /** Marks `hostId` as guarded or unguarded for fake mode checks. */
  setHostGuarded(hostId: string, guarded: boolean): void {
    if (guarded) {
      this.#guardedHosts.add(hostId);
      this.#hostModes.set(hostId, "supervised");
    } else {
      this.#guardedHosts.delete(hostId);
    }
  }

  hostMode(hostId: string | null): Promise<LaunchModeView> {
    if (hostId !== null && this.#guardedHosts.has(hostId)) {
      return Promise.resolve("supervised");
    }
    return Promise.resolve(this.#hostModes.get(hostId) ?? "supervised");
  }

  async setHostMode(hostId: string | null, mode: LaunchModeView): Promise<LaunchModeView> {
    if (mode === "fullAccess") {
      if (hostId !== null && this.#guardedHosts.has(hostId)) {
        throw failure("not_allowed", "Guarded hosts can only run supervised.");
      }
      if (hostId !== null) {
        throw failure(
          "not_allowed",
          "This adapter cannot enforce guard changes on a running agent.",
        );
      }
      if (this.confirmFullAccess && !(await this.confirmFullAccess(hostId))) {
        throw failure("cancelled", "Full access confirmation was cancelled.");
      }
    }
    this.#hostModes.set(hostId, mode);
    return mode;
  }

  async setSessionMode(key: AgentKeyView, mode: LaunchModeView): Promise<LaunchModeView> {
    if (this.#row(key).launchMode === mode) return mode;
    throw failure("not_allowed", "The running process's launch mode is fixed.");
  }

  capabilities(family?: HostFamilyView): Promise<AgentCapabilitiesView[]> {
    return Promise.resolve(this.capabilityRows ?? defaultCapabilities(family));
  }

  async start(request: AgentStartView): Promise<AgentStartResultView> {
    this.starts.push(request);
    const key = this.#add(request, null);
    if (!request.orchestration) return key;
    this.#orchestration.add(agentKeyId(key));
    return { ...key, orchestrationActive: true };
  }

  orchestrationActive(key: AgentKeyView): Promise<boolean> {
    return Promise.resolve(this.#orchestration.has(agentKeyId(key)));
  }

  revokeOrchestration(key: AgentKeyView): Promise<boolean> {
    return Promise.resolve(this.#orchestration.delete(agentKeyId(key)));
  }

  openPlain(request: AgentStartView): AgentKeyView {
    this.starts.push(request);
    return this.#add(request, null, true);
  }

  list(onEvent: (event: AgentListEventView) => void): Promise<() => void> {
    this.#listeners.add(onEvent);
    onEvent({ kind: "rows", rows: [...this.#rows.values()] });
    return Promise.resolve(() => {
      this.#listeners.delete(onEvent);
    });
  }

  cancel(key: AgentKeyView): Promise<void> {
    this.#row(key);
    this.cancels.push(key);
    this.#awaitingReport.add(agentKeyId(key));
    return Promise.resolve();
  }

  async resume(key: AgentKeyView): Promise<AgentKeyView> {
    const row = this.#row(key);
    if (row.cli === null || row.conversation === null) {
      return Promise.reject(failure("not_allowed", "this session has no conversation to resume"));
    }
    const request: AgentStartView = {
      hostId: key.hostId,
      cli: row.cli,
      args: [],
      projectId: row.projectId,
      folder: null,
      executable: null,
    };
    this.starts.push(request);
    const mode =
      row.guardedFullAccess || key.hostId !== null || (await this.hostMode(null)) === "supervised"
        ? "supervised"
        : (row.launchMode ?? "supervised");
    return this.#add(request, row.conversation, false, mode);
  }

  seen(key: AgentKeyView, device: "desktop" | "phone" = "desktop", serial?: string): Promise<void> {
    this.seenCalls.push(key);
    if (serial === undefined || this.#row(key).resultSerial === serial)
      this.#change(key, device === "phone" ? { phoneUnseen: false } : { unseen: false });
    return Promise.resolve();
  }

  /** Hook events report status on `hostId` from now on. */
  trackHooks(hostId: string | null): void {
    this.#hooks.add(hostId);
    for (const row of this.#rows.values()) {
      if (row.key.hostId === hostId) this.#change(row.key, { tracked: HOOKS_TRACKED });
    }
  }

  /** A broker reservation updates the displayed row without confirming a pending cancel. */
  publishHeldPermission(key: AgentKeyView): void {
    this.#change(key, {
      guardHeld: true,
      activity: "needsInput",
      inputKind: "permission",
      question: null,
      askedMs: null,
      source: "hook",
      changedMs: this.now,
      confirmedMs: this.now,
      stale: false,
    });
  }

  /** Evidence arrived for `key`: the fields it changed. */
  report(key: AgentKeyView, patch: Partial<AgentRowView>, attention?: AgentAttentionView): void {
    const old = this.#row(key);
    const ended =
      patch.result != null &&
      (patch.result !== old.result ||
        (patch.activity !== undefined && patch.activity !== old.activity) ||
        old.stale);
    const unseen = patch.result === "completed" || patch.result === "failed";
    this.#change(
      key,
      {
        ...(ended || patch.result === null ? { unseen, phoneUnseen: unseen } : {}),
        resultSerial: ended ? (BigInt(old.resultSerial) + 1n).toString() : old.resultSerial,
        stale: false,
        changedMs: this.now,
        confirmedMs: this.now,
        cancelReport:
          this.#row(key).cancelReport + Number(this.#awaitingReport.delete(agentKeyId(key))),
        ...patch,
      },
      attention,
    );
  }

  /** The link to `hostId` was lost: its rows are stale, and none goes. */
  loseLink(hostId: string | null): void {
    for (const row of this.#rows.values()) {
      if (row.key.hostId === hostId) this.#change(row.key, { stale: true });
    }
  }

  /** Attaches `key`; past {@link MAX_ATTACHED} it is refused with the cap. */
  attach(key: AgentKeyView): void {
    const row = this.#row(key);
    if (row.attached) return;
    const attached = [...this.#rows.values()].filter((each) => each.attached).length;
    if (attached >= MAX_ATTACHED) {
      throw failure(
        "limit_reached",
        `at most ${MAX_ATTACHED} agent sessions can be attached at once: detach one first`,
      );
    }
    this.#change(key, { attached: true });
  }

  /** The stream of `key` ended: the row stays, stale. */
  detach(key: AgentKeyView): void {
    this.#change(key, { attached: false, stale: true });
  }

  /** The runtime confirmed the session is gone. */
  remove(key: AgentKeyView): void {
    this.#row(key);
    this.#rows.delete(agentKeyId(key));
    this.#orchestration.delete(agentKeyId(key));
    this.#awaitingReport.delete(agentKeyId(key));
    this.#emit({ kind: "removed", key });
  }

  rows(): AgentRowView[] {
    return [...this.#rows.values()];
  }

  /**
   * A session the backend found on its host after a restart, under the key
   * the host gives it: two devices that find one session hold one key. Its
   * row starts as the backend's does, unknown and not seen-marked.
   */
  restore(key: AgentKeyView, cli: AgentRowView["cli"], pane: number | null = null): void {
    if (this.#rows.has(agentKeyId(key))) throw failure("already_exists", "the key has a row");
    this.#next += 1;
    const row = this.#fresh(key, cli, null, null, pane, false);
    this.#rows.set(agentKeyId(key), row);
    this.#emit({ kind: "row", row });
  }

  #add(
    request: AgentStartView,
    conversation: string | null,
    plain = false,
    resumeMode?: LaunchModeView,
  ): AgentKeyView {
    const mode =
      resumeMode ??
      (request.hostId === null ? (this.#hostModes.get(null) ?? "supervised") : "supervised");
    if (mode === "fullAccess" && request.hostId !== null) {
      throw failure("not_allowed", "This adapter cannot enforce guard changes on a running agent.");
    }
    const hasApprovalMode = ["claude-code", "codex", "gemini-cli"].includes(request.cli);
    if (mode === "fullAccess" && !hasApprovalMode) {
      throw failure("not_allowed", "This CLI has no approval-mode arguments.");
    }
    this.#next += 1;
    const made = plain
      ? {
          key: { hostId: request.hostId, instance: "plain:" + this.#next, runtimeId: "pty" },
          pane: null,
        }
      : request.hostId && this.#createSession
        ? this.#createSession(request.hostId, request.cli, request.folder)
        : {
            key: { hostId: request.hostId, instance: INSTANCE, runtimeId: `$${this.#next}` },
            pane: null,
          };
    const row = this.#fresh(
      made.key,
      request.cli,
      request.projectId,
      conversation,
      made.pane,
      plain,
    );
    if (hasApprovalMode) row.launchMode = mode;
    this.#rows.set(agentKeyId(made.key), row);
    this.#emit({ kind: "row", row });
    return made.key;
  }

  /** A new row, as the backend makes one: it takes the next start order. */
  #fresh(
    key: AgentKeyView,
    cli: AgentRowView["cli"],
    projectId: string | null,
    conversation: string | null,
    pane: number | null,
    plain: boolean,
  ): AgentRowView {
    const hooks = this.#hooks.has(key.hostId);
    return {
      key,
      cli,
      projectId,
      activity: plain || hooks ? "starting" : "unknown",
      inputKind: null,
      question: null,
      askedMs: null,
      result: null,
      source: null,
      stale: false,
      changedMs: this.now,
      confirmedMs: this.now,
      attached: plain,
      unseen: false,
      resultSerial: "0",
      cancelReport: 0,
      conversation,
      tracked: hooks ? HOOKS_TRACKED : NOTHING_TRACKED,
      pane,
      startOrder: fakeStartOrder(this.#next),
    };
  }

  #row(key: AgentKeyView): AgentRowView {
    const row = this.#rows.get(agentKeyId(key));
    if (!row) throw failure("not_found", "no agent session has this key");
    return row;
  }

  #change(key: AgentKeyView, patch: Partial<AgentRowView>, attention?: AgentAttentionView): void {
    if (patch.changedMs !== undefined || patch.stale) {
      for (const [session, offer] of this.#offers) {
        if (agentKeyId(offer.key) === agentKeyId(key)) this.#offers.delete(session);
      }
    }
    const row = { ...this.#row(key), ...patch, key: this.#row(key).key };
    this.#rows.set(agentKeyId(key), row);
    this.#emit({ kind: "row", row, ...(attention && { attention }) });
  }

  #emit(event: AgentListEventView): void {
    for (const listener of this.#listeners) listener(event);
  }
}

/** Order of a fake session created in the same second as its peers. */
export function fakeStartOrder(sequence: number): string {
  return `0000000000000000000l${sequence.toString(16).padStart(16, "0")}`;
}

export const fakeAgents = new FakeAgents(createFakeAgentSession);

for (const question of readSeed()?.agentQuestions ?? []) {
  fakeAgents.restore(question.key, question.cli, question.pane);
  fakeAgents.report(question.key, {
    projectId: question.project,
    activity: "needsInput",
    inputKind: "question",
    source: "osc7501",
    question: question.text,
  });
}

/** Advertise one question on this stream and acknowledge an answer after its write succeeds. */
export function connectFakeQuestion(
  question: SeedAgentQuestion,
  terminal: Pick<TerminalSession, "id" | "write">,
  output: (bytes: Uint8Array) => void,
): (key: AgentKeyView, revision: string, hotkey: string) => Promise<void> {
  const target = agentKeyId(question.key);
  const waiting = () =>
    fakeAgents
      .rows()
      .find(
        (row) =>
          agentKeyId(row.key) === target &&
          row.activity === "needsInput" &&
          row.inputKind === "question" &&
          row.source === "osc7501" &&
          !row.guardHeld &&
          !row.stale,
      );
  const offer = { revision: "1", session: String(terminal.id), keys: question.keys };
  if (waiting()) {
    fakeAgents.report(question.key, { attached: true, answers: offer });
  }
  const offeredHere = () => {
    const row = waiting();
    return row?.attached && row.answers === offer;
  };
  let writing = false;
  return async (key, revision, hotkey) => {
    const answer = offer.keys.find(([offeredKey]) => offeredKey === hotkey);
    if (
      writing ||
      !answer ||
      agentKeyId(key) !== target ||
      revision !== offer.revision ||
      !offeredHere()
    ) {
      throw failure("not_allowed", "This stream has no matching question or answer.");
    }
    writing = true;
    try {
      await terminal.write(hotkey);
      if (!offeredHere()) return;
      fakeAgents.report(question.key, {
        activity: "working",
        inputKind: null,
        question: null,
        answers: null,
      });
      output(new TextEncoder().encode(`\r\nAnswer received: ${answer[1]}\r\n`));
    } finally {
      writing = false;
    }
  };
}
