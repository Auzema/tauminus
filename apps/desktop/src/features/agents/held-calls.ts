// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type ApprovalView,
  type GuardClient,
  type GuardDecisionView,
  approvalId,
  replyTo,
} from "@/ipc/guard.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";

/** The broker and agent stream both name the registered launch on its saved host. */
export function heldAgentId(host: string | null, token: string | null | undefined): string {
  return JSON.stringify([host, token]);
}

export class HeldCalls {
  readonly #pending = new Map<string, ApprovalView>();
  readonly #listeners = new Set<() => void>();
  #rows: ApprovalView[] = [];
  #active: string | undefined;
  #stop?: (() => void) | undefined;
  #retry?: ReturnType<typeof setTimeout> | undefined;
  #generation = 0;
  #replaying = new Set<string>();
  #client: GuardClient | undefined;

  readonly client: () => Promise<GuardClient>;
  readonly notice: (message: string) => void;
  readonly requested: (call: ApprovalView) => void;
  constructor(
    client: () => Promise<GuardClient>,
    notice: (message: string) => void,
    requested: (call: ApprovalView) => void,
  ) {
    this.client = client;
    this.notice = notice;
    this.requested = requested;
  }
  subscribe = (fn: () => void) => {
    this.#listeners.add(fn);
    return () => {
      this.#listeners.delete(fn);
    };
  };
  getSnapshot = () => this.#rows;
  active = () => (this.#active ? this.#pending.get(this.#active) : undefined);
  #publish() {
    this.#rows = [...this.#pending.values()];
    for (const listener of this.#listeners) listener();
  }
  open(call = this.#rows[0]) {
    if (call && this.#pending.has(approvalId(call))) {
      this.#active = approvalId(call);
      this.#publish();
    }
  }
  close() {
    this.#active = undefined;
    this.#publish();
  }
  async answer(call: ApprovalView, decision: GuardDecisionView, typed: string | null) {
    if (!this.#client || this.active() !== call) throw new Error("That call has ended.");
    await this.#client.reply(replyTo(call, decision, typed));
  }
  start() {
    const generation = ++this.#generation;
    const current = () => generation === this.#generation;
    const retry = () => {
      if (!current()) return;
      const replaying = new Set(this.#pending.size ? this.#pending.keys() : this.#replaying);
      this.dispose();
      this.#replaying = replaying;
      this.#retry = setTimeout(() => this.start(), 1000);
    };
    void this.client()
      .then(async (client) => {
        if (!current()) return;
        this.#client = client;
        const stop = await client.approvals((event) => {
          if (!current()) return;
          if (event.kind === "alive") {
            this.#replaying.clear();
            return;
          }
          if (event.kind === "closed") {
            retry();
            return;
          }
          if (event.kind === "request") {
            const key = approvalId(event.approval);
            if (this.#pending.has(key)) return;
            this.#pending.set(key, event.approval);
            if (!this.#replaying.delete(key)) this.requested(event.approval);
          } else {
            const key = approvalId(event);
            if (!this.#pending.delete(key)) return;
            if (this.#active === key) {
              this.#active = undefined;
              if (event.reason === "answered") {
                const next = this.#pending.values().next().value;
                if (next) this.#active = approvalId(next);
              } else this.notice(event.reason);
            }
          }
          this.#publish();
        });
        if (current()) this.#stop = stop;
        else stop();
      })
      .catch((error: unknown) => {
        if (!current()) return;
        if (this.#active) this.notice(messageOf(error));
        retry();
      });
  }
  dispose() {
    this.#generation++;
    this.#stop?.();
    this.#stop = undefined;
    clearTimeout(this.#retry);
    this.#retry = undefined;
    this.#client = undefined;
    this.#active = undefined;
    this.#replaying.clear();
    this.#pending.clear();
    this.#publish();
  }
}
