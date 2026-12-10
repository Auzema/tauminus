// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type {
  CloudMachineProvider,
  CloudMachineScope,
  CloudMachinesClient,
  CloudMachineView,
} from "@/ipc/cloud-machines.ts";
import { messageOf } from "./hosts-store.ts";

export function providerName(scope: CloudMachineScope): string {
  if ("team" in scope) return "DigitalOcean";
  return "project" in scope ? "Google Cloud" : "EC2";
}

export function scopeLabel(scope: CloudMachineScope): string {
  if ("team" in scope) return `DigitalOcean · ${scope.team} · ${scope.region} · ${scope.context}`;
  if ("project" in scope) return `Google Cloud · ${scope.project} · ${scope.zone}`;
  return `${scope.account} · ${scope.region} · ${scope.profile}`;
}

/** Several CLI profiles can read the same EC2 instance in an account and region. */
function instanceKey(machine: CloudMachineView): string {
  const scope = machine.scope;
  if ("team" in scope) return JSON.stringify(["do", scope.team, machine.instanceId]);
  return JSON.stringify(
    "project" in scope
      ? ["gce", scope.project, scope.zone, machine.instanceId]
      : ["ec2", scope.account, scope.region, machine.instanceId],
  );
}

export function machineKey(machine: CloudMachineView): string {
  return JSON.stringify([
    scopeLabel(machine.scope),
    machine.instanceId,
    machine.clientToken,
    machine.worktree,
    machine.expiresAt,
  ]);
}

interface Inventory {
  loading: boolean;
  providers?: CloudMachineProvider[];
  emptySaved: CloudMachineScope[];
  machines: CloudMachineView[];
  errors: string[];
}

/** The startup scan and the cleanup dialog share one inventory. A provider is queried
 * for a locally saved scope or a scope the user explicitly chooses to inspect. */
export class CloudMachinesStore {
  readonly client: CloudMachinesClient;

  constructor(client: CloudMachinesClient) {
    this.client = client;
  }

  #state: Inventory = { loading: false, machines: [], errors: [], emptySaved: [] };
  #listeners = new Set<() => void>();
  #added = new Map<string, CloudMachineScope>();
  #revision = 0;

  getSnapshot = () => this.#state;
  subscribe = (listener: () => void) => {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  };

  #publish(next: Inventory): void {
    this.#state = next;
    for (const listener of this.#listeners) listener();
  }

  remember(machine: CloudMachineView): void {
    this.#added.set(scopeLabel(machine.scope), machine.scope);
    const key = instanceKey(machine);
    this.#publish({
      ...this.#state,
      machines: [...this.#state.machines.filter((row) => instanceKey(row) !== key), machine],
      emptySaved: this.#state.emptySaved.filter((scope) => {
        const current = machine.scope;
        if ("team" in scope)
          return (
            !("team" in current) || scope.team !== current.team || scope.region !== current.region
          );
        if ("team" in current) return true;
        if ("project" in scope) return !("project" in current) || scope.project !== current.project;
        return (
          "project" in current ||
          scope.account !== current.account ||
          scope.region !== current.region
        );
      }),
    });
  }

  async startup(notify: (message: string) => void): Promise<void> {
    await this.refresh();
    const { machines, errors } = this.#state;
    if (!machines.length && !errors.length) return;
    const local = machines.filter((machine) => machine.localReceiptOnly).length;
    const tagged = machines.length - local;
    const found = tagged ? `${tagged} tagged cloud instance${tagged === 1 ? "" : "s"} found. ` : "";
    const manual = local
      ? `${local} recorded Droplet${local === 1 ? "" : "s"} require${local === 1 ? "s" : ""} manual review. `
      : "";
    const failed = errors.length ? "Some cloud inventory checks failed. " : "";
    notify(`${found}${manual}${failed}Open Worktree machines in the Hosts menu to review.`);
  }

  async refresh(extra?: CloudMachineScope): Promise<void> {
    const revision = ++this.#revision;
    if (extra) this.#added.set(scopeLabel(extra), extra);
    const scopes = new Map(this.#added);
    const saved = new Set<string>();
    const emptySaved: CloudMachineScope[] = [];
    const machines = new Map<string, CloudMachineView>();
    const errors: string[] = [];
    this.#publish({ ...this.#state, loading: true });
    const [available, remembered] = await Promise.allSettled([
      this.client.providers(),
      this.client.scopes(),
    ]);
    const providers = available.status === "fulfilled" ? available.value : [];
    if (available.status === "rejected")
      errors.push(`Cloud CLI availability: ${messageOf(available.reason)}`);
    if (remembered.status === "fulfilled") {
      for (const scope of remembered.value) {
        const label = scopeLabel(scope);
        scopes.set(label, scope);
        saved.add(label);
      }
    } else {
      errors.push(`Saved cloud scopes: ${messageOf(remembered.reason)}`);
    }
    for (const scope of scopes.values()) {
      if (revision !== this.#revision) return;
      try {
        // oxlint-disable-next-line no-await-in-loop -- one provider CLI at a time on desktop startup
        const result = await this.client.list(scope);
        if (!result.incomplete && result.machines.length === 0 && saved.has(scopeLabel(scope)))
          emptySaved.push(scope);
        if (result.incomplete) {
          errors.push(
            `${scopeLabel(scope)}: Incomplete ${providerName(scope)} inventory. Some instances could not be identified. You can clean up the listed instances. New launches in this scope require a complete inventory.`,
          );
        }
        for (const row of result.machines) {
          const key = instanceKey(row);
          const first = machines.get(key);
          if (!first || (first.localReceiptOnly && !row.cleanupReason && !row.localReceiptOnly)) {
            machines.set(key, row);
          } else if (
            !first.projectId &&
            row.projectId &&
            first.clientToken === row.clientToken &&
            first.worktree === row.worktree &&
            first.expiresAt === row.expiresAt
          ) {
            // A later alias can read the local ledger after the first lookup missed its labels.
            machines.set(key, {
              ...first,
              projectId: row.projectId,
              checkout: row.checkout ?? null,
            });
          }
        }
      } catch (error) {
        errors.push(`${scopeLabel(scope)}: ${messageOf(error)}`);
      }
    }
    if (revision === this.#revision)
      this.#publish({
        loading: false,
        providers,
        machines: [...machines.values()],
        errors,
        emptySaved,
      });
  }

  async forget(scope: CloudMachineScope): Promise<void> {
    await this.client.forget(scope);
    this.#added.delete(scopeLabel(scope));
    await this.refresh();
  }
}
