// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { SessionCommandError } from "@/ipc/sessions.ts";

import type {
  AgentInputConfirmationView,
  AgentInputGateView,
  AgentInputGuardView,
  TerminalSession,
} from "@/ipc/index.ts";

export interface AutomaticAdmission {
  write(session: TerminalSession, data: string): Promise<boolean>;
  finish(sent: boolean): void;
}

interface Target {
  readonly title: string;
  readonly defaultTitle?: string;
  readonly sessionId: number | undefined;
  readonly atSecretPrompt: boolean;
  getStatus(): { kind: string };
  withAutomaticInput(admission: AutomaticAdmission, deliver: () => void): void;
}

export type InputDecision<Key> =
  | { kind: "allowed" }
  | {
      kind: "skipped";
      reason: string;
      confirmation: Key | null;
      busy?: boolean;
      uncertain?: boolean | null;
    };

export type UserSendOutcome =
  | { readonly ok: true; readonly cleanupError?: string }
  | {
      readonly ok: false;
      readonly reason: string;
      readonly uncertain?: boolean;
      readonly confirmation?: AgentInputConfirmationView;
    };

export interface SendReport {
  outcome: "skipped" | "sent";
  id: number;
  session: number | undefined;
  target: string;
  action: string;
  reason: string;
  count: number;
  confirmable: boolean;
}

type Check<Key> = (
  session: number,
  confirmed: Key | null,
) => InputDecision<Key> | Promise<InputDecision<Key>>;

type SendCheck = (session: number) => ReturnType<Check<AgentInputConfirmationView>>;

type SendMode =
  | {
      kind: "paste";
      check: SendCheck;
      confirmed: AgentInputConfirmationView | undefined;
      offerConfirmation: boolean;
      verifySource: (() => Promise<string | undefined>) | undefined;
    }
  | {
      kind: "automatic";
      confirmable: boolean;
      reportSent: boolean;
      priority: boolean;
      afterSource: Promise<boolean> | undefined;
      report: ((entry: SendReport) => void) | undefined;
      beforeWrite: (() => string | undefined) | undefined;
    };

export const AUTHENTICATION_PROMPT = "Authentication prompt";

/**
 * A write its transport could not take at once was refused and sent nothing.
 * It is tried again after this wait, doubled each time up to
 * {@link RETRY_MAX_MS}, for at most {@link RETRY_FOR_MS}: at most 23 tries.
 * Each try checks the target first, as it is then.
 */
const RETRY_FIRST_MS = 10;
const RETRY_MAX_MS = 100;
const RETRY_FOR_MS = 2000;

export class AutomaticInput {
  readonly #check: Check<AgentInputConfirmationView>;

  constructor(check: Check<AgentInputConfirmationView>) {
    this.#check = check;
  }

  #disposed = false;
  #serial = 0;
  #reports: SendReport[] = [];
  #listeners = new Set<() => void>();
  #pending = new Map<number, () => Promise<boolean>>();
  #queues = new Map<number, { tail?: Promise<unknown>; depth: number }>();
  #epochs = new WeakMap<Target, number>();

  getSnapshot = () => this.#reports;
  subscribe = (notify: () => void) => {
    this.#listeners.add(notify);
    return () => {
      this.#listeners.delete(notify);
    };
  };

  #publish(reports: SendReport[]) {
    this.#reports = reports;
    for (const notify of this.#listeners) notify();
  }

  dismiss = (id: number) => {
    this.#pending.delete(id);
    this.#publish(this.#reports.filter((entry) => entry.id !== id));
  };

  async confirm(id: number) {
    const retry = this.#pending.get(id);
    if (!retry) return false;
    this.dismiss(id);
    return retry();
  }

  dispose() {
    this.#disposed = true;
    this.#pending.clear();
    this.#publish([]);
    this.#listeners.clear();
  }

  skipped(target: string, session: number | undefined, action: string, reason: string) {
    this.#record(session, target, action, reason);
  }

  #record(
    session: number | undefined,
    target: string,
    action: string,
    reason: string,
    retry?: () => Promise<boolean>,
    outcome: "skipped" | "sent" = "skipped",
    report?: (entry: SendReport) => void,
  ) {
    if (this.#disposed) return;
    const previous = this.#reports.find(
      (row) =>
        !retry &&
        !row.confirmable &&
        row.target === target &&
        row.outcome === outcome &&
        row.session === session &&
        row.action === action &&
        row.reason === reason,
    );
    if (previous) this.#pending.delete(previous.id);
    const id = ++this.#serial;
    const reports = this.#reports.filter((row) => row !== previous);
    if (reports.length >= 64) this.#pending.delete(reports.shift()!.id);
    if (retry) this.#pending.set(id, retry);
    const entry: SendReport = {
      id,
      outcome,
      target,
      action,
      session,
      reason,
      count: (previous?.count ?? 0) + 1,
      confirmable: !!retry,
    };
    this.#publish([...reports, entry]);
    report?.(entry);
  }

  interrupt(
    controller: Target,
    action: string,
    deliver: () => void,
    valid = () => true,
    guards: readonly AgentInputGuardView[] = [],
  ): Promise<boolean> {
    // Earlier keys not yet sent must not follow it.
    this.#epochs.set(controller, (this.#epochs.get(controller) ?? 0) + 1);
    // It queues behind nothing: keys still waiting for a status read are
    // dropped by the epoch above, and the native write decides at once
    // whether the pane's writer can take it, refusing it as busy otherwise.
    const session = controller.sessionId;
    if (session !== undefined) this.#queues.delete(session);
    return this.send(controller, action, deliver, valid, false, false, true, undefined, guards);
  }

  send(
    controller: Target,
    action: string,
    deliver: () => void,
    valid = () => true,
    confirmable = false,
    reportSent = false,
    priority = false,
    afterSource?: Promise<boolean>,
    // What `valid` reads that the backend must see too: checked again where
    // the transport takes the write.
    guards: readonly AgentInputGuardView[] = [],
    report?: (entry: SendReport) => void,
    beforeWrite?: () => string | undefined,
  ): Promise<boolean> {
    return this.#send(
      controller,
      action,
      deliver,
      () => (valid() ? undefined : "Session unavailable"),
      guards,
      { kind: "automatic", confirmable, reportSent, priority, afterSource, report, beforeWrite },
    ).then((outcome) => outcome.ok);
  }

  /** An explicit paste uses its own gate and waits for complete transport delivery. */
  sendUser(
    controller: Target,
    check: SendCheck,
    deliver: () => void,
    valid: () => string | undefined = () => undefined,
    guards: readonly AgentInputGuardView[] = [],
    confirmed?: AgentInputConfirmationView,
    offerConfirmation = false,
    verifySource?: () => Promise<string | undefined>,
  ): Promise<UserSendOutcome> {
    return this.#send(controller, "Paste", deliver, valid, guards, {
      kind: "paste",
      check,
      confirmed,
      offerConfirmation,
      verifySource,
    });
  }

  #send(
    controller: Target,
    action: string,
    deliver: () => void,
    valid: () => string | undefined,
    guards: readonly AgentInputGuardView[],
    mode: SendMode,
  ): Promise<UserSendOutcome> {
    const session = controller.sessionId;
    const target = controller.title || controller.defaultTitle || "Terminal";
    const epoch = this.#epochs.get(controller);
    const automatic = mode.kind === "automatic" ? mode : undefined;
    const skip = (reason: string, retry?: () => Promise<boolean>) => {
      this.#record(session, target, action, reason, retry, "skipped", automatic?.report);
      return { ok: false, reason } as const;
    };
    const invalid = () =>
      this.#disposed ||
      this.#epochs.get(controller) !== epoch ||
      controller.sessionId !== session ||
      controller.getStatus().kind !== "running"
        ? "Session unavailable"
        : controller.atSecretPrompt
          ? AUTHENTICATION_PROMPT
          : valid();
    if (session === undefined) return Promise.resolve(skip("Session unavailable"));
    const run = async (confirmed: AgentInputConfirmationView | null): Promise<UserSendOutcome> => {
      // A peer reserves its position before its source finishes. A source refusal
      // already has a report and cancels the peer's copy.
      if (automatic?.afterSource && !(await automatic.afterSource)) {
        return { ok: false, reason: "Source input was refused" };
      }
      const before = invalid();
      if (before) return skip(before);
      const refuse = (
        decision: Extract<InputDecision<AgentInputConfirmationView>, { kind: "skipped" }>,
      ) => {
        const token = decision.confirmation;
        const retry =
          automatic?.confirmable && token
            ? () => enqueue(token).then((outcome) => outcome.ok)
            : undefined;
        const failed = skip(decision.reason, retry);
        if (decision.uncertain) return { ...failed, uncertain: true };
        return mode.kind === "paste" && mode.offerConfirmation && !mode.confirmed && token
          ? { ...failed, confirmation: token }
          : failed;
      };
      // Only the native write may consume a confirmation. An interrupt never waits for a probe.
      if (confirmed === null && !automatic?.priority) {
        let timer: ReturnType<typeof setTimeout> | undefined;
        try {
          const probe = mode.kind === "paste" ? mode.check(session) : this.#check(session, null);
          const verdict =
            "kind" in probe
              ? probe
              : await Promise.race([
                  probe,
                  new Promise<never>((_, reject) => {
                    timer = setTimeout(() => reject(Error("Status unreadable")), 1500);
                  }),
                ]);
          if (verdict.kind === "skipped") return refuse(verdict);
        } catch {
          return skip("Status unreadable");
        } finally {
          clearTimeout(timer);
        }
      }
      const after = invalid();
      if (after) return skip(after);
      return new Promise<UserSendOutcome>((resolve) => {
        let refusal: Extract<UserSendOutcome, { ok: false }> | undefined;
        const admission: AutomaticAdmission = {
          write: async (stream, data) => {
            const until = Date.now() + RETRY_FOR_MS;
            for (let wait = RETRY_FIRST_MS; ; wait = Math.min(wait * 2, RETRY_MAX_MS)) {
              const changed = invalid() ?? automatic?.beforeWrite?.();
              if (changed || stream.id !== session) {
                refusal = skip(changed ?? "Session unavailable");
                return false;
              }
              let verdict: AgentInputGateView;
              try {
                if (mode.kind === "paste" && mode.verifySource) {
                  // Admission and a busy receiver can both outlive the reviewed source.
                  // oxlint-disable-next-line no-await-in-loop -- each attempt needs a fresh read
                  const sourceProblem = await mode.verifySource();
                  const problem = invalid() ?? sourceProblem;
                  if (problem) {
                    refusal = skip(problem);
                    return false;
                  }
                }
                const write =
                  mode.kind === "paste"
                    ? mode.confirmed || mode.offerConfirmation
                      ? stream.writeUserSend?.(data, guards, mode.confirmed, mode.offerConfirmation)
                      : stream.writeUserSend?.(data, guards)
                    : stream.writeAutomatic?.(data, confirmed, guards);
                if (!write) {
                  refusal = skip("Session unavailable");
                  return false;
                }
                // oxlint-disable-next-line no-await-in-loop -- each retry follows a busy answer
                verdict = await write;
              } catch (error) {
                const failed = skip(
                  mode.kind === "paste" && error instanceof Error
                    ? error.message
                    : "Automatic write could not be verified",
                );
                const unknown =
                  !(error instanceof SessionCommandError) ||
                  !error.code ||
                  error.code === "unconfirmed";
                refusal =
                  mode.kind === "paste" && unknown ? { ...failed, uncertain: true } : failed;
                return false;
              }
              if (verdict.kind === "allowed") return true;
              if (!verdict.busy || automatic?.priority || Date.now() + wait > until) {
                refusal = refuse(verdict);
                return false;
              }
              // oxlint-disable-next-line no-await-in-loop -- each try waits on the one before
              await new Promise((wake) => setTimeout(wake, wait));
            }
          },
          finish: (sent) => {
            if (!sent) {
              resolve(
                refusal ??
                  skip(mode.kind === "paste" ? "Paste was cancelled" : "Input was cancelled"),
              );
              return;
            }
            if (automatic?.reportSent)
              this.#record(session, target, action, "", undefined, "sent", automatic.report);
            resolve({ ok: true });
          },
        };
        controller.withAutomaticInput(admission, deliver);
      });
    };
    const enqueue = (key: AgentInputConfirmationView | null): Promise<UserSendOutcome> => {
      const blocked = invalid();
      if (blocked) return Promise.resolve(skip(blocked));
      const queue = this.#queues.get(session) ?? { depth: 0 };
      if (!automatic?.priority && queue.depth >= 64) return Promise.resolve(skip("Input busy"));
      this.#queues.set(session, queue);
      queue.depth++;
      const tail = queue.tail;
      const next = tail
        ? tail.then(
            () => run(key),
            () => run(key),
          )
        : run(key);
      queue.tail = next;
      const release = () => {
        queue.depth--;
        if (queue.depth === 0 && this.#queues.get(session) === queue) this.#queues.delete(session);
      };
      void next.then(release, release);
      return next;
    };
    return enqueue(null);
  }
}
