// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable no-await-in-loop -- each step of these tests settles before the next */

import { describe, expect, it, vi } from "vitest";

import type { TerminalConfig } from "@/features/terminal/config.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import type { HostOverrides, SettingsClient } from "@/ipc/index.ts";

import { SettingsHub } from "./hub.ts";

const hubOver = (client: SettingsClient) =>
  new SettingsHub(client, document.createElement("div"), () => {});

/** A feed's listener that records the config it was told about. */
function watch(h: SettingsHub, host: string | null) {
  const feed = h.terminalFeed(host);
  const heard: TerminalConfig[] = [];
  feed.subscribe(() => heard.push(feed.current()));
  return { feed, heard };
}

/** An `overrides` call the test answers by hand. */
function held() {
  const asked: ((value: HostOverrides[]) => void)[] = [];
  const failed: ((error: unknown) => void)[] = [];
  const overrides = () =>
    new Promise<HostOverrides[]>((resolve, reject) => {
      asked.push(resolve);
      failed.push(reject);
    });
  return { overrides, asked, failed };
}

describe("SettingsHub.load", () => {
  it("tells the shell what it read", async () => {
    const changed = vi.fn<() => void>();
    const settings = fakeSettings();
    await settings.set("appearance.avatars", false);
    const hub = new SettingsHub(settings, document.createElement("div"), changed);
    await hub.load();
    expect(changed).toHaveBeenCalledOnce();
    expect(hub.showAvatars).toBe(false);
  });

  it("tells the shell when the read fails, with avatars off as in the backend", async () => {
    const changed = vi.fn<() => void>();
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const settings = { ...fakeSettings(), list: () => Promise.reject(new Error("no store")) };
    const hub = new SettingsHub(settings, document.createElement("div"), changed);
    await hub.load();
    warn.mockRestore();
    expect(changed).toHaveBeenCalledOnce();
    expect(hub.showAvatars).toBe(false);
  });
});

it("updates the vault's identity lookup on loading, changing and clearing connection defaults", async () => {
  const client = fakeSettings();
  await client.set("connections.identity", "default");
  await client.override("a", "connections.identity", "personal");
  const hub = hubOver(client);
  await hub.load();
  const before = hub.getIdentityLookup();
  const changed = vi.fn<() => void>();
  const stop = hub.subscribeIdentities(changed);
  expect([before("a"), before("b")]).toEqual(["personal", "default"]);
  hub.take(await client.override("a", "terminal.bell", "off"), "a");
  expect(hub.getIdentityLookup()).toBe(before);
  hub.take(await client.set("connections.identity", "team"));
  expect(hub.getIdentityLookup()("b")).toBe("team");
  hub.take(await client.clearOverride("a", "connections.identity"), "a");
  expect(hub.getIdentityLookup()("a")).toBe("team");
  expect(before("a")).toBe("personal");
  expect(changed).toHaveBeenCalledTimes(2);
  stop();
});

it("looks up each host's own tag, ignores the App's and tells only a tag change", async () => {
  const client = fakeSettings();
  await client.override("a", "connections.tag", "edge");
  await client.set("connections.tagColor", "red");
  const hub = hubOver(client);
  await hub.load();
  const before = hub.getTagLookup();
  expect([before("a"), before("b")]).toEqual([{ text: "edge", color: undefined }, undefined]);
  const changed = vi.fn<() => void>();
  const stop = hub.subscribeTags(changed);
  hub.take(await client.override("a", "terminal.bell", "off"), "a");
  expect(hub.getTagLookup()).toBe(before);
  hub.take(await client.override("b", "connections.tagColor", "green"), "b");
  expect(hub.getTagLookup()("b")).toEqual({ text: undefined, color: "green" });
  hub.take(await client.clearOverride("a", "connections.tag"), "a");
  expect(hub.getTagLookup()("a")).toBeUndefined();
  expect(changed).toHaveBeenCalledTimes(2);
  stop();
});

describe("SettingsHub.onAppChange", () => {
  it("tells each change of the App scope, the first read included, and no host scope", async () => {
    const client = fakeSettings();
    const h = hubOver(client);
    let told = 0;
    const stop = h.onAppChange(() => (told += 1));
    await h.load();
    expect(told).toBe(1);
    h.take(await client.set("files.autoSave", false));
    expect([told, h.autoSave]).toEqual([2, false]);
    h.take(await client.override("a", "terminal.bell", "off"), "a");
    expect(told).toBe(2);
    stop();
    h.take(await client.set("files.autoSave", true));
    expect(told).toBe(2);
  });
});

describe("SettingsHub terminal settings per host", () => {
  it("gives each host its own override and every other host the App value", async () => {
    const client = fakeSettings();
    await client.set("terminal.bell", "sound");
    await client.override("a", "terminal.bell", "off");
    await client.override("a", "terminal.scrollback", 2_000);
    const h = hubOver(client);
    await h.load();
    const seen = (host: string | null) => {
      const config = h.terminalFeed(host).current();
      return [config.bell, config.scrollback];
    };
    expect(seen("a")).toEqual(["off", 2_000]);
    expect(seen("b")).toEqual(["sound", 10_000]);
    expect(seen(null)).toEqual(["sound", 10_000]);
  });

  it("tells only the terminals whose value changed", async () => {
    const client = fakeSettings();
    await client.override("a", "terminal.bell", "off");
    const h = hubOver(client);
    await h.load();
    const a = watch(h, "a");
    const b = watch(h, "b");
    const local = watch(h, null);

    // The App bell reaches b and This computer, not a, which overrides it.
    h.take(await client.set("terminal.bell", "sound"));
    expect([a.heard.length, b.heard.length, local.heard.length]).toEqual([0, 1, 1]);
    // An App value every host inherits reaches all three.
    h.take(await client.set("terminal.cursor", "bar"));
    expect([a.heard.length, b.heard.length, local.heard.length]).toEqual([1, 2, 2]);
    // A host scope change reaches that host's terminals only.
    h.take(await client.override("b", "terminal.scrollback", 3_000), "b");
    expect([a.heard.length, b.heard.length, local.heard.length]).toEqual([1, 3, 2]);
    expect(b.feed.current().scrollback).toBe(3_000);
    // Returning to the App value is a change too.
    h.take(await client.clearOverride("b", "terminal.scrollback"), "b");
    expect(b.feed.current().scrollback).toBe(10_000);
    expect(b.heard).toHaveLength(4);
  });

  it("says nothing for a save that leaves a terminal's value as it was", async () => {
    const client = fakeSettings();
    const h = hubOver(client);
    await h.load();
    const a = watch(h, "a");
    h.take(await client.set("terminal.cursor", "block"));
    h.take(await client.set("appearance.theme", "dark"));
    expect(a.heard).toHaveLength(0);
  });

  it("never lets a late read of the overrides undo what the dialog saved after it began", async () => {
    // Events: R (the read answers with what the file held when it began) and
    // T (the dialog saved or cleared host a's override after the read began).
    // Whatever order they arrive in, T's host keeps what the dialog reported.
    for (const order of [
      ["T", "R"],
      ["R", "T"],
    ] as const) {
      for (const after of ["clear", "change"] as const) {
        const client = fakeSettings();
        await client.override("a", "terminal.bell", "off");
        const answers = held();
        const h = hubOver({ ...client, overrides: answers.overrides });
        const loading = h.load();
        await vi.waitFor(() => expect(answers.asked).toHaveLength(1));
        const stale: HostOverrides[] = [
          { host: "a", values: [{ id: "terminal.bell", value: "off" }] },
          { host: "c", values: [{ id: "terminal.scrollback", value: 4_000 }] },
        ];
        const dialog = async () =>
          h.take(
            after === "clear"
              ? await client.clearOverride("a", "terminal.bell")
              : await client.override("a", "terminal.bell", "sound"),
            "a",
          );
        for (const event of order) {
          if (event === "R") answers.asked[0]?.(stale);
          else await dialog();
          await Promise.resolve();
        }
        await loading;
        const bell = h.terminalFeed("a").current().bell;
        expect(bell, `${order.join("")} ${after}`).toBe(after === "clear" ? "visual" : "sound");
        // A host the dialog did not touch takes the read.
        expect(h.terminalFeed("c").current().scrollback).toBe(4_000);
      }
    }
  });

  it("keeps the overrides it holds when a later read fails, and reads again for a new pane", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const client = fakeSettings();
    await client.override("a", "terminal.bell", "off");
    let fail = false;
    const calls = vi.fn<() => Promise<HostOverrides[]>>(() =>
      fail ? Promise.reject(new Error("no store")) : client.overrides(),
    );
    const h = hubOver({ ...client, overrides: calls });
    await h.load();
    expect(h.terminalFeed("a").current().bell).toBe("off");
    fail = true;
    await h.load();
    expect(h.terminalFeed("a").current().bell).toBe("off");
    warn.mockRestore();
  });

  it("retries a failed first read when the next pane is made, one read at a time", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const client = fakeSettings();
    await client.override("a", "terminal.bell", "off");
    const answers = held();
    const h = hubOver({ ...client, overrides: answers.overrides });
    const first = h.load();
    await vi.waitFor(() => expect(answers.asked).toHaveLength(1));
    answers.failed[0]?.(new Error("no store"));
    await first;
    // Not read yet, so the App value shows.
    expect(h.terminalFeed("a").current().bell).toBe("visual");
    await vi.waitFor(() => expect(answers.asked).toHaveLength(2));
    // Two more panes while that read runs start no other.
    h.terminalFeed("b");
    h.terminalFeed("c");
    expect(answers.asked).toHaveLength(2);
    answers.asked[1]?.(await client.overrides());
    await vi.waitFor(() => expect(h.terminalFeed("a").current().bell).toBe("off"));
    warn.mockRestore();
  });

  it("keeps the defaults for every pane when the App scope cannot be read", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const client = { ...fakeSettings(), list: () => Promise.reject(new Error("no store")) };
    const h = hubOver(client);
    await h.load();
    expect(h.terminalFeed(null).current().scrollback).toBe(10_000);
    warn.mockRestore();
  });
});

describe("SettingsHub.zoomApplication", () => {
  it("scales only the app and clamps quick steps, including after restart", async () => {
    const settings = fakeSettings();
    await settings.set("terminal.size", 19);
    await settings.set("appearance.zoom", 190);
    const factors: number[] = [];
    const hub = hubOver({
      ...settings,
      setZoom: async (factor) => {
        factors.push(factor);
      },
    });
    await hub.load();
    const { heard } = watch(hub, null);
    await Promise.all([hub.zoomApplication(1), hub.zoomApplication(1)]);
    await hub.zoomApplication(-1);
    await hub.zoomApplication(0);
    await expect.poll(() => factors).toEqual([1.9, 2, 1.9, 1]);
    expect(heard).toEqual([]);
    expect((await settings.list()).find((v) => v.id === "terminal.size")?.value.int).toBe(19);
  });

  it("reports a webview refusal and retries without CSS double scaling", async () => {
    const settings = fakeSettings();
    const root = document.createElement("div");
    const failed = vi.fn<(error: unknown) => void>();
    const setZoom = vi
      .fn<(factor: number) => Promise<void>>()
      .mockRejectedValueOnce(new Error("unavailable"))
      .mockResolvedValue(undefined);
    const hub = new SettingsHub({ ...settings, setZoom }, root, () => {}, undefined, failed);
    await hub.load();
    await expect.poll(() => failed.mock.calls.length).toBe(1);
    hub.take(await settings.list());
    await expect.poll(() => setZoom.mock.calls.length).toBe(2);
    expect(root.style.zoom).toBe("");
  });

  it("serializes repeated keys and stops at 50 percent", async () => {
    const settings = fakeSettings();
    await settings.set("appearance.zoom", 70);
    const hub = hubOver(settings);
    await hub.load();
    await Promise.all([hub.zoomApplication(-1), hub.zoomApplication(-1), hub.zoomApplication(-1)]);
    expect((await settings.list()).find((v) => v.id === "appearance.zoom")?.value.int).toBe(50);
  });
});

it("keeps a reset pressed right after a step, and reports a refused write", async () => {
  const settings = fakeSettings();
  const hub = hubOver(settings);
  await hub.load();
  await Promise.all([hub.zoomApplication(1), hub.zoomApplication(0)]);
  expect((await settings.list()).find((v) => v.id === "appearance.zoom")?.source).toBe("default");
  const refused = hubOver({ ...settings, set: () => Promise.reject(new Error("busy")) });
  await refused.load();
  await expect(refused.zoomApplication(1)).rejects.toThrow("busy");
  await expect(refused.zoomApplication(0)).resolves.toBeUndefined();
});
