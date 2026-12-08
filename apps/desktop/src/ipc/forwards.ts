// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type ForwardKindSpec,
  type ForwardShape,
  type ForwardSpec,
  type ForwardState,
  type ServiceSpec,
  commands,
} from "./bindings.ts";
import { type PromptHandler, SessionCommandError, promptChannel } from "./sessions.ts";

export type { ForwardKindSpec, ForwardShape, ForwardSpec, ForwardState, ServiceSpec };

/** Saved forwarding rules: start, apply, stop, check, and what runs. */
export interface ForwardsClient {
  /** Lists rules. A watcher may wait up to ten seconds for an empty table to change. */
  status(waitIfEmpty?: boolean): Promise<ForwardState[]>;
  /**
   * Starts a saved rule and returns the port it listens on. A rule already
   * running keeps running as it started, whatever was saved since.
   */
  start(host: string, rule: string, onPrompt: PromptHandler): Promise<number>;
  /**
   * Applies the saved rule to a running tunnel, or restarts one with nothing
   * pending, and returns the port it listens on. A new port starts first and
   * the old one stops after it is up; when it cannot start, the old one keeps
   * running.
   */
  apply(host: string, rule: string, onPrompt: PromptHandler): Promise<number>;
  /**
   * Asks whether the destination answers, at most once per 2 s per rule.
   * Fails with `not_allowed` when the tunnel is not running.
   */
  check(host: string, rule: string): Promise<ServiceSpec>;
  /** Saves a copy named `<name> copy` that does not start with the host. */
  duplicate(host: string, rule: string): Promise<ForwardSpec>;
  /** False when the rule was not running. */
  stop(host: string, rule: string): Promise<boolean>;
}

/**
 * What the in-memory fake needs from the saved hosts: a host's rules, and a
 * way to save them. The backend keeps both in `hosts.json`.
 */
export interface FakeRules {
  list(host: string): ForwardSpec[];
  save(host: string, rules: ForwardSpec[]): Promise<void>;
}

type Result<T> = Promise<
  | { status: "ok"; data: T }
  | { status: "error"; error: { code: SessionCommandError["code"]; message: string } }
>;

async function unwrap<T>(result: Result<T>): Promise<T> {
  const outcome = await result;
  if (outcome.status === "error") throw new SessionCommandError(outcome.error);
  return outcome.data;
}

export const tauriForwards: ForwardsClient = {
  status: (waitIfEmpty = false) => commands.forwardsStatus(waitIfEmpty),
  start: (host, rule, onPrompt) => {
    const prompts = promptChannel(onPrompt);
    return unwrap(commands.forwardStart(host, rule, prompts));
  },
  apply: (host, rule, onPrompt) => {
    const prompts = promptChannel(onPrompt);
    return unwrap(commands.forwardApply(host, rule, prompts));
  },
  check: (host, rule) => unwrap(commands.forwardCheck(host, rule)),
  duplicate: (host, rule) => unwrap(commands.forwardDuplicate(host, rule)),
  stop: (host, rule) => unwrap(commands.forwardStop(host, rule)),
};
