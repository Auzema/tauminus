// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import type { WorkbenchOptions } from "@/app/window-state.ts";
import { ruleKey } from "@/features/forwards/forwards-store.ts";
import { deviceAddress, endpoint } from "@/features/forwards/tunnels.ts";
import { isProd } from "@/features/hosts/hosts-store.ts";
import type { FakeRule } from "@/ipc/fake-preview.ts";
import {
  SessionCommandError,
  type ForwardSpec,
  type ForwardState,
  type LinkOpener,
  type PreviewClient,
} from "@/ipc/index.ts";

/** Use the route that actually listens while saved edits are waiting for Apply. */
export function previewService(rule: ForwardSpec, state: ForwardState | undefined) {
  const route = state?.running ?? rule;
  const port = state?.phase === "active" && state.transportConnected ? state.port : null;
  return {
    local: route.kind === "local",
    running: port !== null,
    destination: endpoint(route.toHost ?? "localhost", route.toPort ?? 0),
    address: port === null ? undefined : deviceAddress(route.bind, port),
  };
}

/** The checked preview client, native view lifetime and production consents for one window. */
export class PreviewController {
  readonly client: PreviewClient | undefined;
  readonly links: LinkOpener | undefined;
  readonly #app: Workbench;
  readonly #pending = new Map<string, Promise<void>>();
  readonly #confirmed = new Set<string>();

  constructor(app: Workbench, options: WorkbenchOptions) {
    this.#app = app;
    this.client = options.preview;
    this.links = options.links;
  }

  hasConsent(host: string | null, destination: string) {
    return this.#confirmed.has(JSON.stringify([host, destination]));
  }

  confirm(host: string | null, destination: string) {
    this.#confirmed.add(JSON.stringify([host, destination]));
  }

  /** A replacement waits even when its predecessor closed during its asynchronous open. */
  inOrder(project: string, action: () => Promise<void>) {
    const previous = this.#pending.get(project) ?? Promise.resolve();
    const next = previous.catch(() => {}).then(action);
    this.#pending.set(project, next);
    return next.finally(() => {
      if (this.#pending.get(project) === next) this.#pending.delete(project);
    });
  }

  /** Like the native resolver, accept only one active host for this project and rule. */
  sourceFor(ruleId: string, project: string) {
    const running = this.#app.forwards?.getSnapshot().running;
    let source: FakeRule | undefined;
    for (const host of this.#app.hosts.getSnapshot().view.hosts) {
      const state = running?.get(ruleKey(host.id, ruleId));
      if (state?.phase !== "active") continue;
      const rule = host.forwards.find((item) => item.id === ruleId && item.project === project);
      if (!rule) continue;
      if (source) {
        throw new SessionCommandError({
          code: "not_allowed",
          message: "this rule id runs on more than one host of the project",
        });
      }
      source = { ...previewService(rule, state), project, prod: isProd(host) };
    }
    return source;
  }
}
