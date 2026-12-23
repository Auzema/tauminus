// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, test, vi } from "vitest";

import type { ConnectionDefaults } from "@/features/settings-dialog/hub.ts";
import type { HostLinkClient } from "@/ipc/host-links.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import type { InventoryView, LinkView, PreflightClient } from "@/ipc/index.ts";

import { HostSystems, RETRY_MS, SYSTEM_REQUESTS, systemOf } from "./host-systems.ts";

/** An inventory whose `os` check found `system`, failed, or never ran (`undefined`). */
function inventory(system: string | undefined, distroId?: string, checkedMs = 1): InventoryView {
  const probes: InventoryView["probes"] =
    system === undefined
      ? []
      : [
          {
            group: "os",
            status: system === "failed" ? "failed" : "found",
            reason: system === "failed" ? "the host did not answer" : null,
            checkedMs,
            observedMs: system === "failed" ? null : checkedMs,
            data:
              system === "failed"
                ? []
                : [
                    {
                      name: system,
                      ...(distroId && { distroId }),
                      path: "x86_64",
                      version: "10",
                      signedIn: "unknown",
                      login: false,
                      args: [],
                      observedMs: checkedMs,
                    },
                  ],
          },
        ];
  return { probes, defaultShell: null, agents: null, products: [] };
}

interface Pending {
  host: string | null;
  resolve: (view: InventoryView) => void;
  reject: (error: Error) => void;
}

/** A preflight client whose reads wait until the test answers them. */
function client() {
  const reads: Pending[] = [];
  const runs: Pending[] = [];
  const oses: Pending[] = [];
  const shells: Pending[] = [];
  const pending = (list: Pending[], host: string | null) =>
    new Promise<InventoryView>((resolve, reject) => list.push({ host, resolve, reject }));
  const fake: PreflightClient = {
    get: (host) => pending(reads, host),
    run: (host) => pending(runs, host),
    os: (host) => pending(oses, host),
    setDefaultShell: (host) => pending(shells, host),
  };
  return { fake, reads, runs, oses, shells };
}

const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

describe("systemOf", () => {
  test("reads the name the os check found", () => {
    expect(systemOf(inventory("Windows"))).toBe("Windows");
    expect(systemOf(inventory("Darwin"))).toBe("Darwin");
  });

  test.each([
    ["ubuntu", "Ubuntu"],
    ["debian", "Debian"],
    ["alpine", "Alpine Linux"],
    ["raspbian", "Raspberry Pi OS"],
    [undefined, "Linux"],
    ["fedora", "Linux"],
    ["ubuntu-derivative", "Linux"],
    ["windows", "Linux"],
  ])("uses the registered Linux mark for %s", (id, expected) => {
    expect(systemOf(inventory("Linux", id))).toBe(expected);
  });

  test("ignores Linux distribution metadata for other systems", () => {
    expect(systemOf(inventory("Windows", "ubuntu"))).toBe("Windows");
    expect(systemOf(inventory("Darwin", "ubuntu"))).toBe("Darwin");
  });

  test("is undefined when the check failed, never ran or found an empty name", () => {
    expect(systemOf(inventory("failed"))).toBeUndefined();
    expect(systemOf(inventory(undefined))).toBeUndefined();
    expect(systemOf(inventory(""))).toBeUndefined();
  });
});

const noDefaults = (): ConnectionDefaults => ({ identity: "", jump: "" });

/** A link client whose statuses the test sends. */
function links() {
  const listeners = new Map<string, (view: LinkView) => void>();
  let stops = 0;
  const fake: HostLinkClient = {
    subscribe: (id, status) => {
      listeners.set(id, status);
      return () => {
        stops++;
        listeners.delete(id);
      };
    },
    reconnect: async () => {},
    cancel: async () => {},
    disable: async () => {},
  };
  const send = (id: string, kind: "connected" | "disconnected") =>
    listeners.get(id)?.({
      kind: "status",
      // Only whether the link is up matters here.
      connection: kind === "connected" ? { kind } : { kind: "connecting", syncing: false },
      freshness: { kind: "neverRead" },
      unconfirmed: null,
    });
  return { fake, send, listening: (id: string) => listeners.has(id), stops: () => stops };
}

describe("HostSystems", () => {
  test("reads only the system of a never-checked host once, when it connects", async () => {
    const { fake, reads, runs, oses } = client();
    const link = links();
    const systems = new HostSystems(fake, link.fake);
    systems.watch("oci", () => {});
    reads[0]?.resolve({ ...inventory(undefined), probes: [] });
    await settle();
    expect(link.listening("oci")).toBe(true);
    link.send("oci", "disconnected");
    expect(oses).toHaveLength(0);
    link.send("oci", "connected");
    // The OS-only check, never the full preflight with its sign-in probes.
    expect(oses.map((r) => r.host)).toEqual(["oci"]);
    expect(runs).toHaveLength(0);
    expect(link.listening("oci")).toBe(false);
    oses[0]?.resolve(inventory("Linux", "ol"));
    await settle();
    expect(systems.system("oci")).toBe("Linux");
    // Never twice in a run, even when a row asks again.
    systems.watch("oci", () => {});
    link.send("oci", "connected");
    expect(oses).toHaveLength(1);
    expect(runs).toHaveLength(0);
  });

  test("waits for the link again when a never-checked host's row comes back", async () => {
    const { fake, reads, oses } = client();
    const link = links();
    const systems = new HostSystems(fake, link.fake);
    const unwatch = systems.watch("oci", () => {});
    reads[0]?.resolve({ ...inventory(undefined), probes: [] });
    await settle();
    expect(link.listening("oci")).toBe(true);
    // The narrow sidebar closes on Connect: the last row goes away first.
    unwatch();
    expect(link.listening("oci")).toBe(false);
    systems.watch("oci", () => {});
    await settle();
    expect(link.listening("oci")).toBe(true);
    link.send("oci", "connected");
    expect(oses.map((r) => r.host)).toEqual(["oci"]);
  });

  test("asks a host pointed somewhere new again, once it connects", async () => {
    const { fake, reads, oses } = client();
    const link = links();
    const systems = new HostSystems(fake, link.fake);
    const hosts = fakeHosts();
    const pointAt = async (address: string) => {
      await hosts.saveHost({ id: "oci", label: "OCI", address });
      systems.retain(await hosts.list(), noDefaults, new Map());
    };
    await pointAt("10.0.0.1");
    systems.watch("oci", () => {});
    reads[0]?.resolve({ ...inventory(undefined), probes: [] });
    await settle();
    link.send("oci", "connected");
    expect(oses).toHaveLength(1);
    oses[0]?.reject(new Error("timed out"));
    await settle();

    await pointAt("10.0.0.2");
    await settle();
    reads.at(-1)?.resolve({ ...inventory(undefined), probes: [] });
    await settle();
    link.send("oci", "connected");
    expect(oses).toHaveLength(2);
  });

  test("a full check of a never-checked host ends the wait: no second check", async () => {
    const { fake, reads, runs, oses } = client();
    const link = links();
    const systems = new HostSystems(fake, link.fake);
    systems.watch("new", () => {});
    reads[0]?.resolve({ ...inventory(undefined), probes: [] });
    await settle();
    expect(link.listening("new")).toBe(true);
    // Add host runs its own check before the link reports connected.
    const check = systems.client!.run("new");
    runs[0]!.resolve(inventory("Darwin"));
    await check;
    expect(link.listening("new")).toBe(false);
    link.send("new", "connected");
    expect(oses).toHaveLength(0);
    expect(runs).toHaveLength(1);
    expect(systems.system("new")).toBe("Darwin");
  });

  test.each([true, false])(
    "a full check in flight when the OS-only check answers keeps its system (OS-only found: %s)",
    async (osFound) => {
      const { fake, reads, runs, oses } = client();
      const link = links();
      const systems = new HostSystems(fake, link.fake);
      systems.watch("new", () => {});
      reads[0]?.resolve({ ...inventory(undefined), probes: [] });
      await settle();
      // Add host starts its check, then the link comes up and the OS-only check goes out.
      const check = systems.client!.run("new");
      link.send("new", "connected");
      expect(oses).toHaveLength(1);
      oses[0]!.resolve(inventory(osFound ? "Linux" : "failed"));
      await settle();
      runs[0]!.resolve(inventory("Darwin"));
      await check;
      // A found answer that came later wins; a failed one never hides the full check.
      expect(systems.system("new")).toBe(osFound ? "Linux" : "Darwin");
      expect(oses).toHaveLength(1);
      expect(runs).toHaveLength(1);
    },
  );

  test("without an OS-only check it never falls back to the full preflight", async () => {
    const { fake, reads, runs } = client();
    delete fake.os;
    const link = links();
    const systems = new HostSystems(fake, link.fake);
    systems.watch("oci", () => {});
    reads[0]?.resolve({ ...inventory(undefined), probes: [] });
    await settle();
    expect(link.listening("oci")).toBe(false);
    expect(runs).toHaveLength(0);
  });

  test("leaves a host with a kept os check, even a failed one, to explicit checks", async () => {
    const { fake, reads, runs } = client();
    const link = links();
    const systems = new HostSystems(fake, link.fake);
    systems.watch("web", () => {});
    reads[0]?.resolve(inventory("failed"));
    await settle();
    expect(link.listening("web")).toBe(false);
    expect(runs).toHaveLength(0);
  });

  test("stops waiting for the link when the last row goes", async () => {
    const { fake, reads } = client();
    const link = links();
    const systems = new HostSystems(fake, link.fake);
    const unwatch = systems.watch("oci", () => {});
    reads[0]?.resolve({ ...inventory(undefined), probes: [] });
    await settle();
    unwatch();
    expect(link.listening("oci")).toBe(false);
  });

  test("reads a host's kept checks once, however many rows ask", async () => {
    const { fake, reads } = client();
    const systems = new HostSystems(fake);
    let heard = 0;
    systems.watch("web", () => heard++);
    systems.watch("web", () => {});
    expect(reads.map((r) => r.host)).toEqual(["web"]);
    expect(systems.system("web")).toBeUndefined();
    reads[0]?.resolve(inventory("Windows"));
    await settle();
    expect(systems.system("web")).toBe("Windows");
    expect(heard).toBe(1);
    systems.watch("web", () => {});
    expect(reads).toHaveLength(1);
  });

  test("a check run through its client updates the host without a read", async () => {
    const { fake, reads, runs } = client();
    const systems = new HostSystems(fake);
    const run = systems.client?.run("web");
    runs[0]?.resolve(inventory("Darwin"));
    // The caller gets the backend's inventory unchanged.
    expect(run).toBeDefined();
    expect(systemOf(await run!)).toBe("Darwin");
    expect(systems.system("web")).toBe("Darwin");
    systems.watch("web", () => {});
    expect(reads).toHaveLength(0);
  });

  test("drops a read that started before a newer check came in", async () => {
    const { fake, reads, runs } = client();
    const systems = new HostSystems(fake);
    systems.watch("web", () => {});
    const run = systems.client?.run("web");
    runs[0]?.resolve(inventory("Windows"));
    await run;
    // The read answers late with what was kept before the check.
    reads[0]?.resolve(inventory("Linux"));
    await settle();
    expect(systems.system("web")).toBe("Windows");
  });

  test("a check that did not find the system keeps the one found before", async () => {
    const { fake, runs } = client();
    const systems = new HostSystems(fake);
    const first = systems.client?.run("web");
    runs[0]?.resolve(inventory("Windows"));
    await first;
    const second = systems.client?.run("web");
    runs[1]?.resolve(inventory("failed"));
    await second;
    expect(systems.system("web")).toBe("Windows");
  });

  test.each([true, false])(
    "a stored read during a live check cannot hide its result (read first: %s)",
    async (readFirst) => {
      const { fake, reads, runs } = client();
      const systems = new HostSystems(fake);
      const api = systems.client!;
      const live = api.run("web");
      const cached = api.get("web");
      const stored = inventory(readFirst ? undefined : "Windows");
      if (readFirst) {
        reads[0]!.resolve(stored);
        await cached;
      }
      runs[0]!.resolve(inventory("Darwin"));
      await live;
      if (!readFirst) {
        reads[0]!.resolve(stored);
      }
      expect(await cached).toBe(stored);
      expect(systems.system("web")).toBe("Darwin");
    },
  );

  test("a launcher shares the row's lookup and waits for a slot to read another host", async () => {
    const { fake, reads } = client();
    const systems = new HostSystems(fake);
    const api = systems.client!;
    const ids = Array.from({ length: SYSTEM_REQUESTS }, (_, i) => `h${i}`);
    for (const id of ids) systems.watch(id, () => {});
    const shared = api.get("h0");
    const stop = systems.watch("other", () => {});
    const queued = api.get("other");
    stop();
    expect(reads.map((read) => read.host)).toEqual(ids);
    const known = inventory("Darwin");
    reads[0]!.resolve(known);
    expect(await shared).toBe(known);
    await settle();
    expect(reads.map((read) => read.host)).toEqual([...ids, "other"]);
    const failure = new Error("inventory unavailable");
    reads.at(-1)!.reject(failure);
    await expect(queued).rejects.toBe(failure);
  });

  test.each([
    { host: "web", write: "run" },
    { host: "web", write: "setDefaultShell" },
    { host: null, write: "run" },
    { host: null, write: "setDefaultShell" },
  ])("a get after $write for $host reads the committed inventory", async ({ host, write }) => {
    const { fake, reads, runs, shells } = client();
    const systems = new HostSystems(fake);
    const api = systems.client!;
    if (host) systems.watch(host, () => {});
    const before = api.get(host);
    const empty = inventory(undefined);
    const saved = inventory("Linux", "ubuntu");
    saved.defaultShell = "/bin/zsh";
    const commit = write === "run" ? api.run(host) : api.setDefaultShell(host, "/bin/zsh");
    (write === "run" ? runs : shells)[0]!.resolve(saved);
    expect(await commit).toBe(saved);
    const launcher = api.get(host);
    const settings = api.get(host);
    expect(reads).toHaveLength(2);
    reads[0]!.resolve(empty);
    expect(await before).toBe(empty);
    const another = api.get(host);
    expect(reads).toHaveLength(2);
    reads[1]!.resolve(saved);
    for (const result of await Promise.all([launcher, settings, another]))
      expect(result).toBe(saved);
  });

  test("a later live check wins when the desktop clock moves backward", async () => {
    const { fake, runs } = client();
    const systems = new HostSystems(fake);
    const first = systems.client!.run("web");
    runs[0]!.resolve(inventory("Darwin", undefined, 2000));
    await first;
    expect(systems.system("web")).toBe("Darwin");
    const second = systems.client!.run("web");
    runs[1]!.resolve(inventory("Linux", "ubuntu", 1000));
    await second;
    expect(systems.system("web")).toBe("Ubuntu");
  });

  test("keeps no system for This computer: its mark comes from the platform", async () => {
    const { fake, reads, runs } = client();
    const systems = new HostSystems(fake);
    const run = systems.client?.run(null);
    runs[0]?.resolve(inventory("Windows"));
    expect(run).toBeDefined();
    expect(systemOf(await run!)).toBe("Windows");
    expect(reads).toHaveLength(0);
  });

  test(`runs at most ${SYSTEM_REQUESTS} reads at once and the rest in turn`, async () => {
    const { fake, reads } = client();
    const systems = new HostSystems(fake);
    const hosts = Array.from({ length: SYSTEM_REQUESTS + 2 }, (_, i) => `h${i}`);
    for (const host of hosts) systems.watch(host, () => {});
    const unmount = systems.watch("hidden", () => {});
    unmount();
    expect(reads).toHaveLength(SYSTEM_REQUESTS);
    reads[0]?.resolve(inventory("Linux"));
    await settle();
    expect(reads).toHaveLength(SYSTEM_REQUESTS + 1);
    reads[1]?.resolve(inventory(undefined));
    await settle();
    reads[2]?.resolve(inventory(undefined));
    await settle();
    expect(reads.map((r) => r.host)).toEqual(hosts);
    expect(systems.system("h0")).toBe("Linux");
  });

  test("resumes the cooldown on remount and cancels it on the last unmount", async () => {
    vi.useFakeTimers();
    try {
      const { fake, reads } = client();
      const systems = new HostSystems(fake);
      const first = systems.watch("web", () => {});
      const second = systems.watch("web", () => {});
      reads[0]?.reject(new Error("not ready"));
      await vi.advanceTimersByTimeAsync(RETRY_MS / 2);
      first();
      second();
      await vi.advanceTimersByTimeAsync(RETRY_MS / 4);
      const stop = systems.watch("web", () => {});
      await vi.advanceTimersByTimeAsync(RETRY_MS / 4 - 1);
      expect(reads).toHaveLength(1);
      await vi.advanceTimersByTimeAsync(1);
      expect(reads).toHaveLength(2);
      stop();
      reads[1]?.reject(new Error("still not ready"));
      await vi.advanceTimersByTimeAsync(2 * RETRY_MS);
      expect(reads).toHaveLength(2);
    } finally {
      vi.useRealTimers();
    }
  });

  test.each([true, false])(
    "a shell preference save cannot mask an overlapping OS check (shell finishes first: %s)",
    async (shellFirst) => {
      const { fake, reads, runs, shells } = client();
      const systems = new HostSystems(fake);
      const api = systems.client!;
      const ubuntu = inventory("Linux", "ubuntu");
      const debian = inventory("Linux", "debian");
      const initial = api.get("web");
      reads[0]!.resolve(ubuntu);
      await initial;
      const check = api.run("web");
      const preference = api.setDefaultShell("web", "/bin/zsh");
      const saved = { ...ubuntu, defaultShell: "/bin/zsh" };
      if (shellFirst) {
        shells[0]!.resolve(saved);
        await preference;
      }
      runs[0]!.resolve(debian);
      expect(await check).toBe(debian);
      if (!shellFirst) shells[0]!.resolve(saved);
      expect(await preference).toBe(saved);
      expect(systems.system("web")).toBe("Debian");
    },
  );

  test("uses the OS from preflight and returns each caller its own inventory", async () => {
    const { fake, reads, runs, shells } = client();
    const systems = new HostSystems(fake);
    const api = systems.client!;
    const get = api.get("web");
    const run = api.run("web");
    const shell = api.setDefaultShell("web", "/bin/sh");
    shells[0]?.resolve(inventory("Darwin"));
    expect(systemOf(await shell)).toBe("Darwin");
    runs[0]?.resolve(inventory("Linux"));
    expect(systemOf(await run)).toBe("Linux");
    reads[0]?.resolve(inventory("Windows"));
    expect(systemOf(await get)).toBe("Windows");
    expect(systems.system("web")).toBe("Linux");
  });

  test("without a preflight client it asks nothing and knows nothing", () => {
    const systems = new HostSystems(undefined);
    expect(systems.client).toBeUndefined();
    systems.watch("web", () => {});
    expect(systems.system("web")).toBeUndefined();
  });
});
