// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { SessionCommandError, type UpdateView, type UpdatesClient } from "@/ipc/index.ts";

import { UpdatesStore, updateStatusLabel } from "./updates-store.ts";

const DAY = 24 * 60 * 60 * 1000;
const NEW: UpdateView = { version: "0.6.0", current: "0.5.0", date: null, notes: "Faster." };

function memory(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (key) => map.get(key) ?? null,
    key: (at) => [...map.keys()][at] ?? null,
    removeItem: (key) => void map.delete(key),
    setItem: (key, value) => void map.set(key, value),
  };
}

function client(
  found: UpdateView | null | Error,
  events: string[] = [],
  current = "0.5.0",
): { updates: UpdatesClient; checks: () => number } {
  let checks = 0;
  const updates: UpdatesClient = {
    version: async () => ({
      current,
      ready: null,
      startupError: null,
      startupUnresolved: false,
    }),
    check: async () => {
      checks += 1;
      if (found instanceof Error) throw found;
      return { current, update: found };
    },
    install: async (progress) => {
      events.push("install");
      progress(50);
      progress(100);
    },
    postpone: async () => {
      events.push("postpone");
    },
    restart: async () => {
      events.push("restart");
    },
  };
  return { updates, checks: () => checks };
}

describe("UpdatesStore", () => {
  it("looks at start at most once a day, and never once turned off", async () => {
    const storage = memory();
    let now = 10 * DAY;
    const { updates, checks } = client(null);
    await new UpdatesStore(updates, storage, () => now).startup();
    expect(checks()).toBe(1);
    now += DAY - 1;
    await new UpdatesStore(updates, storage, () => now).startup();
    expect(checks()).toBe(1);
    now += 1;
    const store = new UpdatesStore(updates, storage, () => now);
    await store.startup();
    expect(checks()).toBe(2);
    store.setAuto(false);
    now += 5 * DAY;
    const off = new UpdatesStore(updates, storage, () => now);
    expect(off.getSnapshot().auto).toBe(false);
    await off.startup();
    expect(checks()).toBe(2);
  });

  it("a clock set back counts as a day gone", async () => {
    const storage = memory();
    let now = 10 * DAY;
    const { updates, checks } = client(null);
    await new UpdatesStore(updates, storage, () => now).startup();
    now -= DAY;
    await new UpdatesStore(updates, storage, () => now).startup();
    expect(checks()).toBe(2);
  });

  it("loads the running app version and reports it on an up-to-date check", async () => {
    const store = new UpdatesStore(client(null, [], "1.4.2").updates, memory());
    expect(store.getSnapshot().current).toBeUndefined();
    await store.loadVersion();
    expect(store.getSnapshot().current).toBe("1.4.2");

    await store.check(true);
    expect(store.getSnapshot().phase).toBe("up-to-date");
    expect(store.getSnapshot().current).toBe("1.4.2");
  });

  it("surfaces a recovered staged update with error from startup so the user can retry offline", async () => {
    const events: string[] = [];
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.14.0",
          ready: {
            version: "0.15.0",
            current: "0.14.0",
            postponed: true,
            error: "temp dir unavailable",
          },
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => ({ current: "0.14.0", update: null }),
        install: async () => {},
        postpone: async () => {
          events.push("postpone");
        },
        restart: async () => {
          events.push("restart");
        },
      },
      memory(),
    );

    await store.loadVersion();
    expect(store.getSnapshot().phase).toBe("ready");
    expect(store.getSnapshot().update?.version).toBe("0.15.0");
    expect(store.getSnapshot().postponed).toBe(true);
    expect(store.getSnapshot().error).toBe("temp dir unavailable");

    await store.restart();
    expect(events).toEqual(["restart"]);
  });

  it("awaits delayed version recovery before a due startup check so offline check cannot hide it", async () => {
    let resolveVersion:
      | ((value: {
          current: string;
          ready: {
            version: string;
            current: string;
            postponed: boolean;
            error: string | null;
          } | null;
          startupError: string | null;
          startupUnresolved: boolean;
        }) => void)
      | undefined;
    let checkCalls = 0;
    const store = new UpdatesStore(
      {
        version: () =>
          new Promise((resolve) => {
            resolveVersion = resolve;
          }),
        check: async () => {
          checkCalls += 1;
          throw new SessionCommandError({ code: "connect_failed", message: "offline" });
        },
        install: async () => {},
        postpone: async () => {},
        restart: async () => {},
      },
      memory(),
    );

    const boot = store.startup();
    // Even if a manual check fires while version hydration is still in flight,
    // both wait for recovery hydration first.
    const manual = store.check(true);
    resolveVersion?.({
      current: "0.14.0",
      ready: {
        version: "0.15.0",
        current: "0.14.0",
        postponed: false,
        error: "temp dir unavailable",
      },
      startupError: null,
      startupUnresolved: false,
    });
    await Promise.all([boot, manual]);

    expect(checkCalls).toBe(0);
    expect(store.getSnapshot().phase).toBe("ready");
    expect(store.getSnapshot().update?.version).toBe("0.15.0");
    expect(store.getSnapshot().error).toBe("temp dir unavailable");
  });

  it("distinguishes Offline from Failed on check", async () => {
    const offline = new UpdatesStore(
      client(new SessionCommandError({ code: "connect_failed", message: "no route" })).updates,
      memory(),
    );
    await offline.check();
    expect(offline.getSnapshot().phase).toBe("offline");
    expect(updateStatusLabel(offline.getSnapshot())).toBeUndefined();

    const failed = new UpdatesStore(
      client(new SessionCommandError({ code: "protocol_error", message: "HTTP 500" })).updates,
      memory(),
    );
    await failed.check();
    expect(failed.getSnapshot().phase).toBe("failed");
    expect(failed.getSnapshot().failed).toBe("check");
    expect(failed.getSnapshot().error).toBe("HTTP 500");
  });

  it("stops at Ready to restart after download and never restarts on its own", async () => {
    const events: string[] = [];
    const store = new UpdatesStore(client(NEW, events).updates, memory());
    await store.download();
    expect(events).toEqual([]);

    await store.check(false);
    expect(store.getSnapshot().phase).toBe("available");
    expect(updateStatusLabel(store.getSnapshot())).toBe("Update 0.6.0 available");

    await store.download();
    expect(events).toEqual(["install"]);
    expect(store.getSnapshot().phase).toBe("ready");
    expect(store.getSnapshot().progress).toBe(100);
    expect(store.getSnapshot().postponed).toBe(false);
    expect(updateStatusLabel(store.getSnapshot())).toBe("Update 0.6.0 ready to restart");

    // Later postpones in the backend without restarting.
    expect(await store.postpone()).toBe(true);
    expect(store.getSnapshot().phase).toBe("ready");
    expect(store.getSnapshot().postponed).toBe(true);
    expect(events).toEqual(["install", "postpone"]);

    // Restart only happens when explicitly requested.
    await store.restart();
    expect(events).toEqual(["install", "postpone", "restart"]);
  });

  it("keeps the update on download failure so Retry can run without re-checking", async () => {
    const events: string[] = [];
    let shouldFail = true;
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.5.0",
          ready: null,
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => ({ current: "0.5.0", update: NEW }),
        install: async (progress) => {
          events.push("install");
          progress(40);
          if (shouldFail) {
            throw new SessionCommandError({
              code: "protocol_error",
              message: "signature verification failed",
            });
          }
          progress(100);
        },
        postpone: async () => {
          events.push("postpone");
        },
        restart: async () => {
          events.push("restart");
        },
      },
      memory(),
    );

    await store.check(true);
    await store.download();
    expect(store.getSnapshot().phase).toBe("failed");
    expect(store.getSnapshot().failed).toBe("install");
    expect(store.getSnapshot().error).toBe("signature verification failed");
    expect(store.getSnapshot().update).toEqual(NEW);

    shouldFail = false;
    await store.download();
    expect(store.getSnapshot().phase).toBe("ready");
    expect(events).toEqual(["install", "install"]);
  });

  it("maps download connection failures to Offline and retries download without re-checking", async () => {
    let checks = 0;
    let downloads = 0;
    let failOffline = true;
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.5.0",
          ready: null,
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => {
          checks += 1;
          return { current: "0.5.0", update: NEW };
        },
        install: async (progress) => {
          downloads += 1;
          if (failOffline) {
            throw new SessionCommandError({
              code: "connect_failed",
              message: "the download stopped: no data for 60 s",
            });
          }
          progress(100);
        },
        postpone: async () => {},
        restart: async () => {},
      },
      memory(),
    );

    await store.check(true);
    expect(checks).toBe(1);

    await store.download();
    expect(store.getSnapshot().phase).toBe("offline");
    expect(store.getSnapshot().failed).toBe("install");
    expect(store.getSnapshot().update).toEqual(NEW);

    failOffline = false;
    await store.download();
    expect(checks).toBe(1);
    expect(downloads).toBe(2);
    expect(store.getSnapshot().phase).toBe("ready");
  });

  it("clears postponed when Restart fails after disarm, but retains it when disarm itself fails", async () => {
    let restartError: SessionCommandError = new SessionCommandError({
      code: "store_failed",
      message: "could not disarm postponed update before launch: disk read-only",
    });
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.14.0",
          ready: { version: "0.15.0", current: "0.14.0", postponed: false, error: null },
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => ({ current: "0.14.0", update: null }),
        install: async () => {},
        postpone: async () => {},
        restart: async () => {
          throw restartError;
        },
      },
      memory(),
    );

    await store.loadVersion();
    expect(await store.postpone()).toBe(true);
    expect(store.getSnapshot().postponed).toBe(true);

    // Disarm failure (`store_failed`): on-disk postponed flag is still armed.
    await store.restart();
    expect(store.getSnapshot().phase).toBe("ready");
    expect(store.getSnapshot().postponed).toBe(true);
    expect(store.getSnapshot().error).toContain("could not disarm");

    // Launch failure after disarm (`launch_failed`): on-disk flag is disarmed, so clear postponed.
    restartError = new SessionCommandError({
      code: "launch_failed",
      message: "failed to spawn staged installer",
    });
    await store.restart();
    expect(store.getSnapshot().phase).toBe("ready");
    expect(store.getSnapshot().postponed).toBe(false);
    expect(store.getSnapshot().error).toBe("failed to spawn staged installer");
  });

  it("prefers explicit non-network backend error over navigator.onLine === false", async () => {
    const original = Object.getOwnPropertyDescriptor(globalThis.navigator, "onLine");
    Object.defineProperty(globalThis.navigator, "onLine", {
      value: false,
      configurable: true,
    });
    try {
      const store = new UpdatesStore(
        {
          version: async () => ({
            current: "0.5.0",
            ready: null,
            startupError: null,
            startupUnresolved: false,
          }),
          check: async () => ({ current: "0.5.0", update: NEW }),
          install: async () => {
            throw new SessionCommandError({
              code: "protocol_error",
              message: "local installer verification failed",
            });
          },
          postpone: async () => {},
          restart: async () => {},
        },
        memory(),
      );
      await store.check(true);
      await store.download();
      expect(store.getSnapshot().phase).toBe("failed");
      expect(store.getSnapshot().failed).toBe("install");
      expect(store.getSnapshot().error).toBe("local installer verification failed");
    } finally {
      if (original) {
        Object.defineProperty(globalThis.navigator, "onLine", original);
      } else {
        delete (globalThis.navigator as { onLine?: boolean }).onLine;
      }
    }
  });

  it("serializes overlapping restart requests and preserves postponed when disarm fails", async () => {
    let restartCalls = 0;
    let rejectFirst: ((error: Error) => void) | undefined;
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.14.0",
          ready: { version: "0.15.0", current: "0.14.0", postponed: false, error: null },
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => ({ current: "0.14.0", update: null }),
        install: async () => {},
        postpone: async () => {},
        restart: () => {
          restartCalls += 1;
          return new Promise<void>((_, reject) => {
            rejectFirst = reject;
          });
        },
      },
      memory(),
    );

    await store.loadVersion();
    expect(await store.postpone()).toBe(true);

    const first = store.restart();
    const second = store.restart();
    expect(restartCalls).toBe(1);
    expect(store.getSnapshot().restarting).toBe(true);

    rejectFirst?.(
      new SessionCommandError({
        code: "store_failed",
        message: "could not disarm postponed update",
      }),
    );
    await Promise.all([first, second]);

    expect(store.getSnapshot().restarting).toBe(false);
    expect(store.getSnapshot().postponed).toBe(true);
    expect(store.getSnapshot().error).toBe("could not disarm postponed update");
  });

  it("preserves a startup rejection error across a due startup() check until the user clicks Retry", async () => {
    let checkCalls = 0;
    let versionCalls = 0;
    let startupState: "unreadable" | "recovered" | "cleared" = "unreadable";
    const store = new UpdatesStore(
      {
        version: async () => {
          versionCalls += 1;
          if (startupState === "unreadable") {
            return {
              current: "0.14.0",
              ready: null,
              startupError:
                "Could not read the staged update manifest; any postponed update may still launch on a later start.",
              startupUnresolved: true,
            };
          }
          if (startupState === "recovered") {
            return {
              current: "0.14.0",
              ready: { version: "0.15.0", current: "0.14.0", postponed: true, error: null },
              startupError: null,
              startupUnresolved: false,
            };
          }
          return {
            current: "0.14.0",
            ready: null,
            startupError: null,
            startupUnresolved: false,
          };
        },
        check: async () => {
          checkCalls += 1;
          return { current: "0.14.0", update: NEW };
        },
        install: async () => {},
        postpone: async () => {},
        restart: async () => {},
      },
      memory(),
    );

    // Even when the daily automatic check is due, startup() keeps the rejection visible.
    await store.startup();
    expect(checkCalls).toBe(0);
    expect(store.getSnapshot().phase).toBe("failed");
    expect(store.getSnapshot().failed).toBe("check");
    expect(store.getSnapshot().error).toContain("may still launch on a later start");

    // Retry while local staging is still unreadable keeps the warning visible and skips remote check.
    await store.check(true);
    expect(versionCalls).toBe(2);
    expect(checkCalls).toBe(0);
    expect(store.getSnapshot().phase).toBe("failed");

    // Once readable again, Retry recovers the postponed local update without hitting the release server.
    startupState = "recovered";
    await store.check(true);
    expect(versionCalls).toBe(3);
    expect(checkCalls).toBe(0);
    expect(store.getSnapshot().phase).toBe("ready");
    expect(store.getSnapshot().postponed).toBe(true);
    expect(store.getSnapshot().update?.version).toBe("0.15.0");
  });

  it("keeps a newly discovered local rejection visible after Retry until a subsequent Retry checks the server", async () => {
    let checkCalls = 0;
    let mode: "unreadable" | "rejected" = "unreadable";
    const store = new UpdatesStore(
      {
        version: async () =>
          mode === "unreadable"
            ? {
                current: "0.14.0",
                ready: null,
                startupError:
                  "Could not read the staged update manifest; any postponed update may still launch on a later start.",
                startupUnresolved: true,
              }
            : {
                current: "0.14.0",
                ready: null,
                startupError: "staged bundle signature verification failed",
                startupUnresolved: false,
              },
        check: async () => {
          checkCalls += 1;
          return { current: "0.14.0", update: NEW };
        },
        install: async () => {},
        postpone: async () => {},
        restart: async () => {},
      },
      memory(),
    );

    await store.startup();
    expect(store.getSnapshot().phase).toBe("failed");

    // First Retry rechecks local staging and discovers the bundle was tampered;
    // it must stop and show that rejection instead of immediately checking the server.
    mode = "rejected";
    await store.check(true);
    expect(checkCalls).toBe(0);
    expect(store.getSnapshot().phase).toBe("failed");
    expect(store.getSnapshot().error).toBe("staged bundle signature verification failed");

    // Subsequent Retry checks the release server for a fresh package.
    await store.check(true);
    expect(checkCalls).toBe(1);
    expect(store.getSnapshot().phase).toBe("available");
    expect(store.getSnapshot().update).toEqual(NEW);
  });

  it("keeps a staged-bundle rejection discovered during a pending initial version load visible across a waiting check()", async () => {
    let checkCalls = 0;
    let resolveVersion:
      | ((status: {
          current: string;
          ready: null;
          startupError: string | null;
          startupUnresolved: boolean;
        }) => void)
      | undefined;
    const store = new UpdatesStore(
      {
        version: () =>
          new Promise((resolve) => {
            resolveVersion = resolve;
          }),
        check: async () => {
          checkCalls += 1;
          return { current: "0.14.0", update: NEW };
        },
        install: async () => {},
        postpone: async () => {},
        restart: async () => {},
      },
      memory(),
    );

    // Start the initial version request, then click "Check for updates" while it is still pending.
    const initialLoad = store.loadVersion();
    const waitingCheck = store.check(true);

    resolveVersion?.({
      current: "0.14.0",
      ready: null,
      startupError: "staged bundle signature verification failed",
      startupUnresolved: false,
    });
    await Promise.all([initialLoad, waitingCheck]);

    // The newly discovered rejection must stay visible without hitting the release server.
    expect(checkCalls).toBe(0);
    expect(store.getSnapshot().phase).toBe("failed");
    expect(store.getSnapshot().failed).toBe("check");
    expect(store.getSnapshot().error).toBe("staged bundle signature verification failed");

    // A subsequent explicit Retry checks the release server for a fresh package.
    await store.check(true);
    expect(checkCalls).toBe(1);
    expect(store.getSnapshot().phase).toBe("available");
    expect(store.getSnapshot().update).toEqual(NEW);
  });

  it("reports download progress and stops in Ready to restart when finished", async () => {
    let step: ((percent: number) => void) | undefined;
    let finish: (() => void) | undefined;
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.5.0",
          ready: null,
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => ({ current: "0.5.0", update: NEW }),
        install: (progress) =>
          new Promise<void>((resolve) => {
            step = progress;
            finish = resolve;
          }),
        postpone: async () => {},
        restart: async () => {},
      },
      memory(),
    );
    await store.check(false);
    const downloading = store.download();
    step?.(42);
    expect(store.getSnapshot().phase).toBe("downloading");
    expect(store.getSnapshot().progress).toBe(42);
    expect(updateStatusLabel(store.getSnapshot())).toBe("Downloading 0.6.0 (42%)");
    finish?.();
    await downloading;
    expect(store.getSnapshot().phase).toBe("ready");
    expect(store.getSnapshot().progress).toBe(100);
  });
});
