// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// An in-memory host inventory for tests and the `e2e` build. It keeps the backend's
// rules: a default shell must be one a successful check found, a failed check keeps
// the last known facts, and a terminal launch reads the default at the moment it opens.

import type { AgentsView, DiscoveryView, InventoryView, ProbeView } from "./bindings.ts";
import { fakeAgentProducts } from "./fake-agent-products.ts";
import type { PreflightClient } from "./preflight.ts";
import { type LocalShellView, SessionCommandError } from "./sessions.ts";

/** The shells the fake finds on This computer, bash the login shell. */
export const FAKE_LOCAL_SHELLS: readonly LocalShellView[] = [
  { path: "/bin/bash", name: "bash", default: true },
  { path: "/bin/zsh", name: "zsh", default: false },
  { path: "/usr/bin/fish", name: "fish", default: false },
];

/** The shells the fake finds on an SSH host. */
const REMOTE_SHELLS: readonly { path: string; name: string }[] = [
  { path: "/bin/bash", name: "bash" },
  { path: "/usr/bin/zsh", name: "zsh" },
];

/** One terminal the fake opened, and the shell it started. `undefined` is the host's own default. */
interface FakeLaunch {
  host: string | null;
  shell: string | undefined;
}

const fact = (
  name: string,
  path: string,
  version: string | null,
  signedIn = "unknown",
  login = false,
): DiscoveryView => ({ name, path, version, signedIn, login, args: [], observedMs: null });

const probe = (
  group: string,
  status: string,
  now: number,
  data: DiscoveryView[],
  reason: string | null = null,
): ProbeView => ({
  group,
  status,
  reason,
  checkedMs: now,
  observedMs: status === "failed" ? null : now,
  data: data.map((d) => ({ ...d, observedMs: now })),
});

function foundProbes(host: string | null, now: number): ProbeView[] {
  const shells =
    host === null
      ? FAKE_LOCAL_SHELLS.map((s) => fact(s.name, s.path, `${s.name} 5`, "unknown", s.default))
      : REMOTE_SHELLS.map((s, i) => fact(s.name, s.path, `${s.name} 5`, "unknown", i === 0));
  return [
    probe("os", "found", now, [{ ...fact("Linux", "x86_64", "6.12"), distroId: "ubuntu" }]),
    probe("shells", "found", now, shells),
    probe("access", "found", now, [fact("dev", "1000", null)]),
    probe("claude", "notFound", now, [], "not installed"),
    probe("codex", "found", now, [fact("codex", "/usr/bin/codex", "codex 1.0", "signedIn")]),
    probe("opencode", "found", now, [fact("opencode", "/usr/bin/opencode", "1.0")]),
    probe("gemini", "notFound", now, [], "not installed"),
  ];
}

type FakeInstall = AgentsView["installs"][number];

/** One installation, with the fields a test leaves out at their unknown values. */
const install = (fields: Partial<FakeInstall> & { paths: string[] }): FakeInstall => ({
  product: null,
  evidence: null,
  candidates: [],
  target: fields.paths[0] ?? null,
  state: "itself",
  source: null,
  version: null,
  versionFrom: null,
  stale: false,
  ...fields,
});

/** The agent CLI installations the fake's inventory read finds on every host. */
function foundAgents(now: number): AgentsView {
  return {
    status: "found",
    reason: null,
    checkedMs: now,
    observedMs: now,
    installs: [
      install({
        product: "codex",
        evidence: "entryPoint",
        paths: ["/usr/bin/codex"],
        target: "/usr/lib/node_modules/@openai/codex/bin/codex.js",
        state: "resolved",
        source: { kind: "npm", name: "@openai/codex" },
        version: "1.0.0",
        versionFrom: "packageMetadata",
      }),
      // OpenCode's bare version banner does not name it, so the backend
      // leaves a copy outside its package layouts unconfirmed.
      install({ candidates: ["opencode"], paths: ["/usr/bin/opencode"] }),
      install({
        product: "qwen-code",
        evidence: "entryPoint",
        paths: ["/usr/bin/qwen", "/usr/local/bin/qwen"],
        target: "/usr/lib/node_modules/@qwen-code/qwen-code/cli-entry.js",
        state: "resolved",
        source: { kind: "npm", name: "@qwen-code/qwen-code" },
        version: "0.31.0",
        versionFrom: "packageMetadata",
      }),
      install({ candidates: ["goose"], paths: ["/usr/local/bin/goose"] }),
      install({ candidates: ["goose"], paths: ["/home/dev/.local/bin/goose"] }),
    ],
  };
}

interface Stored {
  probes: ProbeView[];
  defaultShell: string | null;
  agents?: AgentsView | null;
}

export class FakeInventory implements PreflightClient {
  readonly #hosts = new Map<string | null, Stored>();
  /** The terminals opened since the last reset, oldest first. */
  readonly launches: FakeLaunch[] = [];
  /** Makes the next checks fail with this reason; `undefined` lets them succeed. */
  failChecksWith: string | undefined;
  /** The clock of the checks, in ms. */
  now = 1_700_000_000_000;

  reset(): void {
    this.#hosts.clear();
    this.launches.length = 0;
    this.failChecksWith = undefined;
  }

  #view(host: string | null): InventoryView {
    const stored = this.#hosts.get(host) ?? { probes: [], defaultShell: null };
    // As the backend: a failed check keeps the system its last check named.
    const os = stored.probes.find((p) => p.group === "os");
    const known = (os?.status === "found" || os?.status === "failed") && os.data.length > 0;
    return {
      probes: stored.probes.map((p) => ({ ...p, data: p.data.map((d) => ({ ...d })) })),
      defaultShell: stored.defaultShell,
      agents: stored.agents ? structuredClone(stored.agents) : null,
      // The fake's hosts are all Linux.
      products: fakeAgentProducts(known ? "linux" : "notKnown"),
    };
  }

  get(host: string | null): Promise<InventoryView> {
    return Promise.resolve(this.#view(host));
  }

  run(host: string | null): Promise<InventoryView> {
    this.now += 1000;
    const before = this.#hosts.get(host);
    if (this.failChecksWith !== undefined) {
      const reason = this.failChecksWith;
      const groups = ["os", "shells", "access", "claude", "codex", "opencode", "gemini"];
      const probes = groups.map((group) => {
        const old = before?.probes.find((p) => p.group === group);
        return {
          group,
          status: "failed",
          reason,
          checkedMs: this.now,
          observedMs: old?.observedMs ?? null,
          data: old?.data ?? [],
        };
      });
      // A failed read keeps the installs of the last one that concluded,
      // stale; the first read that fails has none, as the backend's.
      const installs = structuredClone(before?.agents?.installs ?? []);
      for (const kept of installs) kept.stale = true;
      const agents: AgentsView = {
        status: "failed",
        reason,
        checkedMs: this.now,
        observedMs: before?.agents?.observedMs ?? null,
        installs,
      };
      this.#hosts.set(host, { probes, defaultShell: before?.defaultShell ?? null, agents });
      return Promise.resolve(this.#view(host));
    }
    const probes = foundProbes(host, this.now);
    const kept = before?.defaultShell;
    const stillThere = probes.find((p) => p.group === "shells")?.data.some((d) => d.path === kept);
    this.#hosts.set(host, {
      probes,
      defaultShell: stillThere ? (kept ?? null) : null,
      agents: foundAgents(this.now),
    });
    return Promise.resolve(this.#view(host));
  }

  /** Reads only the system. A failure is answered but not kept, as in the backend. */
  os(host: string | null): Promise<InventoryView> {
    this.now += 1000;
    const before = this.#hosts.get(host) ?? { probes: [], defaultShell: null };
    if (this.failChecksWith !== undefined) {
      const old = before.probes.find((p) => p.group === "os");
      const failed: ProbeView = {
        group: "os",
        status: "failed",
        reason: this.failChecksWith,
        checkedMs: this.now,
        observedMs: old?.observedMs ?? null,
        data: old?.data ?? [],
      };
      const view = this.#view(host);
      view.probes = [...view.probes.filter((p) => p.group !== "os"), failed];
      return Promise.resolve(view);
    }
    const os = foundProbes(host, this.now).find((p) => p.group === "os")!;
    this.#hosts.set(host, {
      ...before,
      probes: [...before.probes.filter((p) => p.group !== "os"), os],
    });
    return Promise.resolve(this.#view(host));
  }

  setDefaultShell(host: string | null, path: string | null): Promise<InventoryView> {
    const stored = this.#hosts.get(host);
    const shells = stored?.probes.find((p) => p.group === "shells");
    if (host === null && path === null) {
      if (stored) stored.defaultShell = null;
      return Promise.resolve(this.#view(host));
    }
    if (!stored || shells?.status !== "found" || !shells.data.some((d) => d.path === path)) {
      return Promise.reject(
        new SessionCommandError({
          code: "store_failed",
          message: "invalid default shell: not a valid discovered shell",
        }),
      );
    }
    stored.defaultShell = path;
    return Promise.resolve(this.#view(host));
  }

  /** The shells the launcher lists for This computer, or `undefined` before any check. */
  localShells(): LocalShellView[] | undefined {
    const stored = this.#hosts.get(null);
    const shells = stored?.probes.find((p) => p.group === "shells")?.data ?? [];
    if (shells.length === 0) return undefined;
    const chosen =
      shells.find((s) => s.path === stored?.defaultShell) ?? shells.find((s) => s.login);
    const views = shells.map((s) => ({
      path: s.path,
      name: s.name,
      default: s === chosen,
    }));
    return views.toSorted((a, b) => Number(b.default) - Number(a.default));
  }

  /** The shell a terminal opened now on `host` starts, as the backend picks it at launch. */
  launchShell(host: string | null): string | undefined {
    if (host === null) return this.localShells()?.find((s) => s.default)?.path;
    return this.#hosts.get(host)?.defaultShell ?? undefined;
  }

  /** Called by the fake sessions as a terminal opens. */
  recordLaunch(host: string | null, requested?: string): void {
    this.launches.push({ host, shell: requested ?? this.launchShell(host) });
  }
}

/** The inventory every fake session and Settings share. */
export const fakeInventory = new FakeInventory();
export const fakePreflight = (): PreflightClient => fakeInventory;
