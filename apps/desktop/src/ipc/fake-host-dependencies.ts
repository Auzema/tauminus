// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { HostDependenciesClient, HostDependencyView } from "./host-dependencies.ts";

const fakeDependencyIds = ["claude", "codex", "opencode", "gemini"] as const;

function initial(id: string): HostDependencyView {
  return {
    id,
    status: "notChecked",
    version: null,
    availableVersion: null,
    source: null,
    reason: null,
    instructions: "Check the original installation instructions on this host.",
    checkedMs: null,
  };
}

export class FakeHostDependencies implements HostDependenciesClient {
  readonly saved = new Map<string | null, HostDependencyView[]>();
  get(host: string | null) {
    return Promise.resolve({ rows: this.saved.get(host) ?? fakeDependencyIds.map(initial) });
  }
  async check(host: string | null): ReturnType<HostDependenciesClient["check"]> {
    const { rows } = await this.get(host);
    // One check reads every row at once, as the backend's does.
    const at = Date.now();
    const next = rows.map((row) =>
      Object.assign(
        {},
        row,
        { checkedMs: at },
        row.id === "claude" && row.version === null
          ? {
              status: "updateAvailable" as const,
              version: "2.1.4",
              availableVersion: "2.1.5",
              source: "Node package",
            }
          : row.id === "gemini" && row.version === null
            ? { status: "installed" as const, version: "0.73.0" }
            : row.status === "notChecked"
              ? { status: "notInstalled" as const }
              : {},
      ),
    );
    this.saved.set(host, next);
    return { rows: next };
  }
}

export const fakeHostDependencies = new FakeHostDependencies();
