// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { fakeProjects } from "./fake-projects.ts";

function memory(): Storage {
  const rows = new Map<string, string>();
  return {
    get length() {
      return rows.size;
    },
    clear: () => rows.clear(),
    getItem: (key) => rows.get(key) ?? null,
    setItem: (key, value) => {
      rows.set(key, value);
    },
    removeItem: (key) => {
      rows.delete(key);
    },
    key: (index) => [...rows.keys()][index] ?? null,
  };
}

describe("the e2e projects.json stand-in", () => {
  it("reopens added/renamed/reordered projects with stable IDs and never reuses a deleted ID", async () => {
    const storage = memory();
    const folders = ["/work/a", "/work/b", "/work/c", "/work/d"].map((path) => ({
      host: null,
      path,
    }));
    const first = fakeProjects({ storage, folders });
    const a = (await first.add({ host: null, path: "/work/a", name: "A" })).added;
    const b = (await first.add({ host: null, path: "/work/b", name: "B" })).added;
    const deleted = (await first.add({ host: null, path: "/work/c", name: "Delete me" })).added;
    await first.rename(a.id, "Renamed");
    await first.moveRelative(a.id, { kind: "stepDown" });
    await first.remove(deleted.id);
    const expected = await first.list();
    const reopened = fakeProjects({ storage, folders });
    expect(reopened.restored).toBe(true);
    expect(await reopened.list()).toEqual(expected);
    expect((await reopened.list()).map((project) => project.id)).toEqual([b.id, a.id]);
    expect(reopened.commandsRun()).toBe(0);
    const next = (await reopened.add({ host: null, path: "/work/d", name: "D" })).added;
    expect(next.id).not.toBe(deleted.id);
    expect(next.id).not.toBe(a.id);
    expect(next.id).not.toBe(b.id);
    await reopened.remove(a.id);
    await reopened.remove(b.id);
    await reopened.remove(next.id);
    const empty = fakeProjects({ storage, folders });
    expect(empty.restored).toBe(true);
    expect(await empty.list()).toEqual([]);
  });

  it("keeps the in-memory fixture usable if browser storage is unavailable", async () => {
    const storage = memory();
    storage.getItem = () => {
      throw new Error("storage disabled");
    };
    storage.setItem = () => {
      throw new Error("storage disabled");
    };
    const client = fakeProjects({ storage, folders: [{ host: null, path: "/work/a" }] });
    expect(client.restored).toBe(false);
    await client.add({ host: null, path: "/work/a", name: "A" });
    expect(await client.list()).toHaveLength(1);
  });
});
