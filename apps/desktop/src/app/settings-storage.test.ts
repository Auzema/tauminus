// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";

import { fakeSettings } from "@/ipc/fake-settings.ts";
import { SessionCommandError } from "@/ipc/index.ts";
import type { SettingsClient } from "@/ipc/settings.ts";

import {
  SettingsStorage,
  decodeLegacy,
  migrateLegacyKeys,
  openSettingsStorage,
} from "./settings-storage.ts";

function memory(initial: Record<string, string> = {}): Storage {
  const data = new Map(Object.entries(initial));
  return {
    get length() {
      return data.size;
    },
    key: (i: number) => [...data.keys()][i] ?? null,
    getItem: (k: string) => data.get(k) ?? null,
    setItem: (k: string, v: string) => void data.set(k, v),
    removeItem: (k: string) => void data.delete(k),
    clear: () => data.clear(),
  };
}

const LEGACY = {
  "tauminus.theme": "dark",
  "tauminus.keymap": '{"tab.new":"Ctrl+T"}',
  "tauminus.sidebar": "0",
  "tauminus.updates.auto": "0",
  "tauminus.updates.last": "1700000000000",
  "tauminus.vault.idleMinutes": "30",
};

const left = (s: Storage) => Object.keys(LEGACY).filter((k) => s.getItem(k) !== null);

describe("legacy key migration", () => {
  it("leaves no legacy key in storage and keeps every value", async () => {
    const base = memory({ ...LEGACY, "tauminus.workspaces": "{}" });
    const client = fakeSettings();
    const storage = await openSettingsStorage(base, client);
    expect(left(base)).toEqual([]);
    // Not a setting: untouched.
    expect(base.getItem("tauminus.workspaces")).toBe("{}");
    for (const [key, text] of Object.entries(LEGACY)) expect(storage?.getItem(key)).toBe(text);
  });

  it("is idempotent when the keys survive a stop before deletion", async () => {
    const client = fakeSettings();
    const first = (await migrateLegacyKeys(memory(LEGACY), client)).report;
    // The keys are back, as if the webview stopped before it removed them.
    const base = memory(LEGACY);
    await client.set("appearance.theme", "light");
    const second = (await migrateLegacyKeys(base, client)).report;
    expect(second).toEqual(first);
    expect(left(base)).toEqual([]);
    const storage = new SettingsStorage(base, client, await client.list());
    expect(storage.getItem("tauminus.theme")).toBe("light");
  });

  it("keeps and reports a legacy value that changed after the import", async () => {
    const client = fakeSettings();
    await migrateLegacyKeys(memory(LEGACY), client);
    const base = memory({ ...LEGACY, "tauminus.theme": "light" });
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const { report } = await migrateLegacyKeys(base, client);
    expect(report.kept.map((k) => k.key)).toEqual(["tauminus.theme"]);
    expect(base.getItem("tauminus.theme")).toBe("light");
    expect(left(base)).toEqual(["tauminus.theme"]);
    const storage = new SettingsStorage(base, client, await client.list());
    expect(storage.getItem("tauminus.theme")).toBe("dark");
    expect(warn).toHaveBeenCalled();
    warn.mockRestore();
  });

  it("deletes nothing when the backend fails", async () => {
    const base = memory(LEGACY);
    const client: SettingsClient = {
      ...fakeSettings(),
      importLegacy: () => Promise.reject(new Error("store failed")),
    };
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    expect(await openSettingsStorage(base, client)).toBe(base);
    expect(left(base)).toHaveLength(6);
    warn.mockRestore();
  });
});

describe("settings storage", () => {
  it("reads a default as absent and writes through to the store", async () => {
    const base = memory();
    const client = fakeSettings();
    const storage = new SettingsStorage(base, client, await client.list());
    expect(storage.getItem("tauminus.sidebar")).toBeNull();
    storage.setItem("tauminus.sidebar", "0");
    expect(storage.getItem("tauminus.sidebar")).toBe("0");
    await Promise.resolve();
    const view = (await client.list()).find((v) => v.id === "layout.sidebarOpen");
    expect(view?.value).toEqual({ bool: false });
    expect(base.getItem("tauminus.sidebar")).toBeNull();
  });

  it("passes other keys to the browser storage and ignores a value that does not fit", async () => {
    const base = memory();
    const client = fakeSettings();
    const storage = new SettingsStorage(base, client, await client.list());
    storage.setItem("tauminus.workspaces", "x");
    expect(base.getItem("tauminus.workspaces")).toBe("x");
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    storage.setItem("tauminus.theme", "purple");
    expect(storage.getItem("tauminus.theme")).toBeNull();
    warn.mockRestore();
  });

  it("falls back to what it knew when the backend refuses a write", async () => {
    const client: SettingsClient = {
      ...fakeSettings(),
      set: () => Promise.reject(new Error("no")),
    };
    const storage = new SettingsStorage(memory(), client, await client.list());
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    storage.setItem("tauminus.theme", "dark");
    expect(storage.getItem("tauminus.theme")).toBe("dark");
    await new Promise((r) => setTimeout(r, 0));
    expect(storage.getItem("tauminus.theme")).toBeNull();
    warn.mockRestore();
  });
});

describe("a value that changes during the migration", () => {
  it("is kept and reported, never deleted", async () => {
    const base = memory(LEGACY);
    const real = fakeSettings();
    const client: SettingsClient = {
      ...real,
      // The user changes the theme while the list call is pending.
      list: async () => {
        base.setItem("tauminus.theme", "light");
        return real.list();
      },
    };
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const { report } = await migrateLegacyKeys(base, client);
    expect(base.getItem("tauminus.theme")).toBe("light");
    expect(report.delete).not.toContain("tauminus.theme");
    expect(report.kept.map((k) => k.key)).toEqual(["tauminus.theme"]);
    expect(report.kept[0]?.why).toMatch(/after the snapshot/u);
    // The other five keys went.
    expect(left(base)).toEqual(["tauminus.theme"]);
    // The next start sees a changed value and keeps it, reporting it again.
    const next = await migrateLegacyKeys(base, real);
    expect(next.report.kept.map((k) => k.key)).toEqual(["tauminus.theme"]);
    expect(base.getItem("tauminus.theme")).toBe("light");
    warn.mockRestore();
  });

  it("a key removed meanwhile stays removed", async () => {
    const base = memory(LEGACY);
    const real = fakeSettings();
    const client: SettingsClient = {
      ...real,
      list: async () => {
        base.removeItem("tauminus.sidebar");
        return real.list();
      },
    };
    const { report } = await migrateLegacyKeys(base, client);
    expect(report.kept).toEqual([]);
    expect(left(base)).toEqual([]);
  });
});

describe("start-up failures", () => {
  afterEach(() => vi.useRealTimers());

  it("keeps every key and its value when the list fails after a successful import", async () => {
    const base = memory(LEGACY);
    const real = fakeSettings();
    const client: SettingsClient = {
      ...real,
      list: () => Promise.reject(new Error("list failed")),
    };
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const storage = await openSettingsStorage(base, client);
    expect(storage).toBe(base);
    expect(left(base)).toHaveLength(6);
    expect(base.getItem("tauminus.theme")).toBe("dark");
    // The next start finds the marker, lists, and deletes.
    const again = await openSettingsStorage(base, real);
    expect(left(base)).toEqual([]);
    expect(again?.getItem("tauminus.theme")).toBe("dark");
    warn.mockRestore();
  });

  it("starts on the browser's storage when the store is slow, and never deletes later", async () => {
    vi.useFakeTimers();
    const base = memory(LEGACY);
    let release: (() => void) | undefined;
    const real = fakeSettings();
    const client: SettingsClient = {
      ...real,
      list: () =>
        new Promise((resolve) => {
          release = () => void real.list().then(resolve);
        }),
    };
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const opened = openSettingsStorage(base, client, 100);
    await vi.advanceTimersByTimeAsync(150);
    expect(await opened).toBe(base);
    release?.();
    await vi.advanceTimersByTimeAsync(10);
    expect(left(base)).toHaveLength(6);
    warn.mockRestore();
  });
});

/** A promise that rejects when `fail` is called. */
function failLater() {
  const controller = new AbortController();
  const promise = new Promise<void>((_resolve, reject) => {
    controller.signal.addEventListener("abort", () => reject(new Error("first failed")));
  });
  return { promise, fail: () => controller.abort() };
}

describe("write ordering and removal", () => {
  it("a late failure of an earlier write does not undo a later success", async () => {
    const real = fakeSettings();
    const first = failLater();
    let calls = 0;
    const client: SettingsClient = {
      ...real,
      set: async (id, value) => {
        calls += 1;
        if (calls === 1) {
          await first.promise;
        }
        return real.set(id, value);
      },
    };
    const storage = new SettingsStorage(memory(), client, await client.list());
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    storage.setItem("tauminus.theme", "light");
    storage.setItem("tauminus.theme", "dark");
    await Promise.resolve();
    first.fail();
    await new Promise((r) => setTimeout(r, 0));
    expect(storage.getItem("tauminus.theme")).toBe("dark");
    expect((await real.list()).find((v) => v.id === "appearance.theme")?.value).toEqual({
      text: "dark",
    });
    warn.mockRestore();
  });

  it("a failure of the latest write shows what the store holds", async () => {
    const real = fakeSettings();
    await real.set("appearance.theme", "light");
    const client: SettingsClient = { ...real, set: () => Promise.reject(new Error("no")) };
    const storage = new SettingsStorage(memory(), client, await client.list());
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    storage.setItem("tauminus.theme", "dark");
    expect(storage.getItem("tauminus.theme")).toBe("dark");
    await new Promise((r) => setTimeout(r, 0));
    expect(storage.getItem("tauminus.theme")).toBe("light");
    warn.mockRestore();
  });

  it("removeItem resets the setting instead of writing its default", async () => {
    const client = fakeSettings();
    await client.set("layout.sidebarOpen", false);
    const set = vi.spyOn(client, "set");
    const storage = new SettingsStorage(memory(), client, await client.list());
    storage.removeItem("tauminus.sidebar");
    expect(storage.getItem("tauminus.sidebar")).toBeNull();
    await new Promise((r) => setTimeout(r, 0));
    const view = (await client.list()).find((v) => v.id === "layout.sidebarOpen");
    expect(view?.source).toBe("default");
    expect(set).not.toHaveBeenCalled();
  });

  it("clear resets every settings key and empties the browser's storage", async () => {
    const base = memory({ "tauminus.workspaces": "{}" });
    const client = fakeSettings();
    await client.set("appearance.theme", "dark");
    await client.set("vault.idleMinutes", 30);
    const storage = new SettingsStorage(base, client, await client.list());
    storage.clear();
    await new Promise((r) => setTimeout(r, 0));
    expect(base.getItem("tauminus.workspaces")).toBeNull();
    expect(storage.getItem("tauminus.theme")).toBeNull();
    const sources = (await client.list()).map((v) => v.source);
    expect(new Set(sources)).toEqual(new Set(["default"]));
  });
});

async function kinds(id: string) {
  const list = await fakeSettings().list();
  return list.find((v) => v.id === id)?.kind;
}

/** The next `list` answers `ms` late, as a slow IPC would; later ones are quick. */
function slowFirstList(client: SettingsClient, ms: number): SettingsClient {
  let slow = true;
  return {
    ...client,
    list: async (host) => {
      const views = await client.list(host);
      if (slow) {
        slow = false;
        await new Promise((resolve) => setTimeout(resolve, ms));
      }
      return views;
    },
  };
}

/**
 * A client whose `set` answers Busy at once. The change finishes `after` ms
 * later (committing, or failing). `settled` waits for that, up to 30 s per
 * call like the backend, and says pending when the bound ran out first.
 */
function busyClient(real: SettingsClient, after: number, fails = false) {
  const calls = { settled: 0 };
  let finished: Promise<void> = Promise.resolve();
  const client: SettingsClient = {
    ...real,
    set: (id, value) => {
      finished = new Promise<void>((resolve) => {
        setTimeout(() => {
          if (fails) resolve();
          else void real.set(id, value).then(() => resolve());
        }, after);
      });
      return Promise.reject(new SessionCommandError({ code: "busy", message: "may still apply" }));
    },
    settled: async () => {
      calls.settled += 1;
      const done = await Promise.race([
        finished.then(() => true),
        new Promise<boolean>((resolve) => setTimeout(() => resolve(false), 30_000)),
      ]);
      return { pending: !done, settings: await real.list() };
    },
  };
  return { client, calls };
}

describe("a write the backend still had pending for long", () => {
  afterEach(() => vi.useRealTimers());

  it("is shown when it lands 6 s after Busy", async () => {
    vi.useFakeTimers();
    const { client } = busyClient(fakeSettings(), 6000);
    const storage = new SettingsStorage(memory(), client, await client.list());
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    storage.setItem("tauminus.theme", "dark");
    await vi.advanceTimersByTimeAsync(5500);
    expect(storage.getItem("tauminus.theme")).toBeNull();
    await vi.advanceTimersByTimeAsync(1500);
    expect(storage.getItem("tauminus.theme")).toBe("dark");
    warn.mockRestore();
  });

  it("is shown when the first list answers late and the change lands at 6 s", async () => {
    vi.useFakeTimers();
    const { client } = busyClient(fakeSettings(), 6000);
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    // The shim's own initial list is quick; the first one after Busy is slow.
    const slow = slowFirstList(client, 500);
    const initial = await client.list();
    const shim = new SettingsStorage(memory(), slow, initial);
    shim.setItem("tauminus.theme", "dark");
    await vi.advanceTimersByTimeAsync(5900);
    expect(shim.getItem("tauminus.theme")).toBeNull();
    await vi.advanceTimersByTimeAsync(1000);
    expect(shim.getItem("tauminus.theme")).toBe("dark");
    warn.mockRestore();
  });

  it("is shown when the first list answers late and the change lands at 40 s", async () => {
    vi.useFakeTimers();
    const { client, calls } = busyClient(fakeSettings(), 40_000);
    const initial = await client.list();
    const shim = new SettingsStorage(memory(), slowFirstList(client, 500), initial);
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    shim.setItem("tauminus.theme", "dark");
    await vi.advanceTimersByTimeAsync(35_000);
    expect(calls.settled).toBe(2);
    expect(shim.getItem("tauminus.theme")).toBeNull();
    await vi.advanceTimersByTimeAsync(6000);
    expect(shim.getItem("tauminus.theme")).toBe("dark");
    warn.mockRestore();
  });

  it("is shown when it lands 40 s after Busy, after a second wait round", async () => {
    vi.useFakeTimers();
    const { client, calls } = busyClient(fakeSettings(), 40_000);
    const storage = new SettingsStorage(memory(), client, await client.list());
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    storage.setItem("tauminus.theme", "dark");
    await vi.advanceTimersByTimeAsync(35_000);
    // The first wait ended pending at 30 s and was asked again.
    expect(calls.settled).toBe(2);
    expect(storage.getItem("tauminus.theme")).toBeNull();
    await vi.advanceTimersByTimeAsync(6000);
    expect(storage.getItem("tauminus.theme")).toBe("dark");
    expect(calls.settled).toBe(2);
    warn.mockRestore();
  });

  it("keeps the old value and stops waiting when the change fails", async () => {
    vi.useFakeTimers();
    const real = fakeSettings();
    await real.set("appearance.theme", "light");
    const { client, calls } = busyClient(real, 3000, true);
    const storage = new SettingsStorage(memory(), client, await client.list());
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    storage.setItem("tauminus.theme", "dark");
    await vi.advanceTimersByTimeAsync(60_000);
    expect(storage.getItem("tauminus.theme")).toBe("light");
    expect(calls.settled).toBe(1);
    warn.mockRestore();
  });
});

describe("a write the backend still had pending", () => {
  afterEach(() => vi.useRealTimers());

  it("is shown once it lands, after the first re-read still saw the old value", async () => {
    vi.useFakeTimers();
    const { client } = busyClient(fakeSettings(), 300);
    const storage = new SettingsStorage(memory(), client, await client.list());
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    storage.setItem("tauminus.theme", "dark");
    expect(storage.getItem("tauminus.theme")).toBe("dark");
    // The first re-read comes back with the previous value.
    await vi.advanceTimersByTimeAsync(50);
    expect(storage.getItem("tauminus.theme")).toBeNull();
    await vi.advanceTimersByTimeAsync(400);
    expect(storage.getItem("tauminus.theme")).toBe("dark");
    warn.mockRestore();
  });

  it("stops polling when a newer write supersedes it", async () => {
    vi.useFakeTimers();
    const real = fakeSettings();
    let calls = 0;
    const client: SettingsClient = {
      ...real,
      set: (id, value) => {
        calls += 1;
        if (calls === 1) {
          return Promise.reject(new SessionCommandError({ code: "busy", message: "pending" }));
        }
        return real.set(id, value);
      },
    };
    const list = vi.spyOn(client, "list");
    const storage = new SettingsStorage(memory(), client, await client.list());
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    storage.setItem("tauminus.theme", "dark");
    await vi.advanceTimersByTimeAsync(10);
    storage.setItem("tauminus.theme", "light");
    const before = list.mock.calls.length;
    await vi.advanceTimersByTimeAsync(6000);
    expect(list.mock.calls.length).toBe(before);
    expect(storage.getItem("tauminus.theme")).toBe("light");
    warn.mockRestore();
  });
});

describe("legacy reading rules", () => {
  // The same table is in the domain crate (`legacy_reading_rules_are_pinned`);
  // the backend's rule wins.
  it("reads numbers as the backend does", async () => {
    const kind = await kinds("updates.lastCheck");
    if (!kind) throw new Error("missing kind");
    for (const ok of ["0", "12", "+5", " 7 ", "9007199254740991"]) {
      expect(decodeLegacy(kind, ok)).not.toBeUndefined();
    }
    for (const bad of ["", "1e3", "0x10", "5.0", "1_000", "-1", "9007199254740992", "\uFF19"]) {
      expect(decodeLegacy(kind, bad)).toBeUndefined();
    }
  });

  it("reads flags, choices, text and ranges as the backend does", async () => {
    const flag = await kinds("layout.sidebarOpen");
    const theme = await kinds("appearance.theme");
    const keymap = await kinds("input.keymap");
    const idle = await kinds("vault.idleMinutes");
    if (!flag || !theme || !keymap || !idle) throw new Error("missing kind");
    for (const bad of ["", "true", "2", " 1"]) expect(decodeLegacy(flag, bad)).toBeUndefined();
    expect(decodeLegacy(flag, "1")).toBe(true);
    expect(decodeLegacy(theme, "dark")).toBe("dark");
    expect(decodeLegacy(theme, "Dark")).toBeUndefined();
    expect(decodeLegacy(keymap, "x".repeat(16384))).toBeDefined();
    expect(decodeLegacy(keymap, "x".repeat(16385))).toBeUndefined();
    expect(decodeLegacy(idle, "1440")).toBe(1440);
    expect(decodeLegacy(idle, "0")).toBeUndefined();
    expect(decodeLegacy(idle, "1441")).toBeUndefined();
  });
});
