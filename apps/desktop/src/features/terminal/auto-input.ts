// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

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
  | { kind: "skipped"; reason: string; confirmation: Key | null; busy?: boolean };

export type UserSendOutcome =
  | { readonly ok: true; readonly cleanupError?: string }
  | { readonly ok: false; readonly reason: string };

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
    if (this.#disposed) return false;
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
    return false;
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
    const session = controller.sessionId;
    const target = controller.title || controller.defaultTitle || "Terminal";
    const epoch = this.#epochs.get(controller);
    const skip = (reason: string, retry?: () => Promise<boolean>) =>
      this.#record(session, target, action, reason, retry, "skipped", report);
    // A sign-in prompt is named before the caller's own checks, which also
    // fail there: the report says why the pane took nothing.
    const invalid = () =>
      this.#epochs.get(controller) !== epoch ||
      controller.sessionId !== session ||
      controller.getStatus().kind !== "running"
        ? "Session unavailable"
        : controller.atSecretPrompt
          ? "Authentication prompt"
          : valid()
            ? undefined
            : "Session unavailable";
    if (session === undefined) return Promise.resolve(skip("Session unavailable"));
    const run = async (confirmed: AgentInputConfirmationView | null): Promise<boolean> => {
      // Reserve this position at acceptance. Later peer input stays behind the
      // suffix, and a refusal on its source cancels this copy.
      if (afterSource && !(await afterSource)) return false;
      const before = invalid();
      if (this.#disposed || before) return skip(before ?? "Session unavailable");
      const refuse = (
        decision: Extract<InputDecision<AgentInputConfirmationView>, { kind: "skipped" }>,
      ) => {
        const token = decision.confirmation;
        return skip(decision.reason, confirmable && token ? () => enqueue(token) : undefined);
      };
      // Confirmation is checked and consumed only by the native write. Probing with it
      // here could spend it while a paste or production guard still awaits a decision.
      // An interrupt waits for no probe: the native write decides at once.
      if (confirmed === null && !priority) {
        let timer: ReturnType<typeof setTimeout> | undefined;
        try {
          const probe = this.#check(session, null);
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
      if (this.#disposed || after) return skip(after ?? "Session unavailable");
      return new Promise<boolean>((resolve) => {
        let reported = false;
        const admission: AutomaticAdmission = {
          write: async (stream, data) => {
            const until = Date.now() + RETRY_FOR_MS;
            for (let wait = RETRY_FIRST_MS; ; wait = Math.min(wait * 2, RETRY_MAX_MS)) {
              // Checked right before each native write, which never waits
              // for its transport: no write goes out on an older check.
              const changed = invalid() ?? beforeWrite?.();
              if (this.#disposed || changed || stream.id !== session || !stream.writeAutomatic) {
                reported = true;
                return skip(changed ?? "Session unavailable");
              }
              let verdict: AgentInputGateView;
              try {
                // oxlint-disable-next-line no-await-in-loop -- a retry follows a busy answer
                verdict = await stream.writeAutomatic(data, confirmed, guards);
              } catch {
                reported = true;
                return skip("Automatic write could not be verified");
              }
              if (verdict.kind === "allowed") return true;
              if (!verdict.busy || priority || Date.now() + wait > until) {
                reported = true;
                return refuse(verdict);
              }
              // oxlint-disable-next-line no-await-in-loop -- each try waits on the one before
              await new Promise((wake) => setTimeout(wake, wait));
            }
          },
          finish: (sent) => {
            if (sent && reportSent)
              this.#record(session, target, action, "", undefined, "sent", report);
            if (!sent && !reported) skip("Input was cancelled");
            resolve(sent);
          },
        };
        controller.withAutomaticInput(admission, deliver);
      });
    };
    const enqueue = (key: AgentInputConfirmationView | null): Promise<boolean> => {
      const blocked = invalid();
      if (this.#disposed || blocked) return Promise.resolve(skip(blocked ?? "Session unavailable"));
      const queue = this.#queues.get(session) ?? { depth: 0 };
      if (!priority && queue.depth >= 64) return Promise.resolve(skip("Input busy"));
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

  /**
   * Sends an explicit user paste (such as diff line notes) into an identified
   * agent session through the user-send gate and transport-level admission.
   */
  sendUser(
    controller: Target,
    check: (
      session: number,
    ) =>
      | InputDecision<AgentInputConfirmationView>
      | Promise<InputDecision<AgentInputConfirmationView>>,
    deliver: () => void,
    valid: () => string | undefined = () => undefined,
    guards: readonly AgentInputGuardView[] = [],
  ): Promise<UserSendOutcome> {
    const session = controller.sessionId;
    const epoch = this.#epochs.get(controller);
    const invalid = (): string | undefined =>
      this.#disposed ||
      this.#epochs.get(controller) !== epoch ||
      controller.sessionId !== session ||
      controller.getStatus().kind !== "running"
        ? "Session unavailable"
        : controller.atSecretPrompt
          ? "the terminal is asking for a password or another secret"
          : valid();
    if (session === undefined) {
      return Promise.resolve({ ok: false, reason: "Session unavailable" });
    }
    const run = async (): Promise<UserSendOutcome> => {
      const before = invalid();
      if (before) return { ok: false, reason: before };
      let timer: ReturnType<typeof setTimeout> | undefined;
      try {
        const probe = check(session);
        const verdict =
          "kind" in probe
            ? probe
            : await Promise.race([
                probe,
                new Promise<never>((_, reject) => {
                  timer = setTimeout(() => reject(new Error("Status unreadable")), 1500);
                }),
              ]);
        if (verdict.kind === "skipped") {
          return { ok: false, reason: verdict.reason };
        }
      } catch {
        return { ok: false, reason: "Status unreadable" };
      } finally {
        clearTimeout(timer);
      }
      const after = invalid();
      if (after) return { ok: false, reason: after };
      return new Promise<UserSendOutcome>((resolve) => {
        let failureReason: string | undefined;
        const admission: AutomaticAdmission = {
          write: async (stream, data) => {
            const until = Date.now() + RETRY_FOR_MS;
            for (let wait = RETRY_FIRST_MS; ; wait = Math.min(wait * 2, RETRY_MAX_MS)) {
              const changed = invalid();
              if (changed || stream.id !== session || !stream.writeUserSend) {
                failureReason = changed ?? "Session unavailable";
                return false;
              }
              let verdict: AgentInputGateView;
              try {
                // oxlint-disable-next-line no-await-in-loop -- a retry follows a busy answer
                verdict = await stream.writeUserSend(data, guards);
              } catch (error) {
                failureReason =
                  error instanceof Error ? error.message : "Automatic write could not be verified";
                return false;
              }
              if (verdict.kind === "allowed") return true;
              if (!verdict.busy || Date.now() + wait > until) {
                failureReason = verdict.reason;
                return false;
              }
              // oxlint-disable-next-line no-await-in-loop -- each try waits on the one before
              await new Promise((wake) => setTimeout(wake, wait));
            }
          },
          finish: (sent) => {
            resolve(
              sent ? { ok: true } : { ok: false, reason: failureReason ?? "Paste was cancelled" },
            );
          },
        };
        controller.withAutomaticInput(admission, deliver);
      });
    };
    const blocked = invalid();
    if (blocked) return Promise.resolve({ ok: false, reason: blocked });
    const queue = this.#queues.get(session) ?? { depth: 0 };
    if (queue.depth >= 64) return Promise.resolve({ ok: false, reason: "Input busy" });
    this.#queues.set(session, queue);
    queue.depth++;
    const tail = queue.tail;
    const next = tail
      ? tail.then(
          () => run(),
          () => run(),
        )
      : run();
    queue.tail = next;
    const release = () => {
      queue.depth--;
      if (queue.depth === 0 && this.#queues.get(session) === queue) this.#queues.delete(session);
    };
    void next.then(release, release);
    return next;
  }
}
