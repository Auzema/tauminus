// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import type { EntryView } from "@/ipc/index.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { copySelection, restartGroup, type CopyGroup } from "./sftp-copy.ts";

const cancelPrompt = () => Promise.resolve({ kind: "cancel" as const });

describe("copySelection", () => {
  it("enqueues two files and all the files in a folder in a single group", async () => {
    const client = fakeFiles();
    const upload = vi
      .spyOn(client, "upload")
      .mockResolvedValueOnce(1)
      .mockResolvedValueOnce(2)
      .mockResolvedValueOnce(3);
    const mkdir = vi
      .spyOn(client, "change")
      .mockResolvedValue({ id: 4, workPath: "/staged/photos" });
    const session = (await client.open("db", () => Promise.resolve({ kind: "cancel" }))).id;
    const ids: number[] = [];
    await copySelection(
      client,
      { host: "", path: "/home/me" },
      { host: "db", path: "/home/ops", session },
      [
        { name: "one", kind: "file" },
        { name: "two", kind: "file" },
        { name: "photos", kind: "dir" },
      ],
      false,
      ids,
    );
    expect(ids).toEqual([1, 2, 4, 3]);
    expect(upload.mock.calls.map((args) => args.slice(1, 3))).toEqual([
      ["/home/me/one", "/home/ops"],
      ["/home/me/two", "/home/ops"],
      ["/home/me/photos/cat.jpg", "/staged/photos"],
    ]);
    expect(mkdir).toHaveBeenCalledWith(session, {
      kind: "transferMkdir",
      parent: "/home/ops",
      name: "photos",
      local_source: true,
      mode: null,
      modified: null,
    });
  });
  it("records both saved hosts for an empty folder copied from another host", async () => {
    const client = fakeFiles();
    const src = await client.open("source", cancelPrompt);
    const dst = await client.open("destination", cancelPrompt);
    vi.spyOn(client, "list").mockResolvedValue({ path: "/empty", parent: "/", entries: [] });
    const ids: number[] = [];
    await copySelection(
      client,
      { host: "source", session: src.id, path: "/" },
      { host: "destination", session: dst.id, path: "/home/ops" },
      [{ kind: "dir", name: "empty", mode: 0o700 }],
      false,
      ids,
    );
    const row = (await client.transfers()).find((item) => item.id === ids[0]);
    expect(row?.hosts).toEqual(["destination", "source"]);
  });
  it("rejects copying a directory into itself before creating it", async () => {
    const client = fakeFiles();
    const mkdir = vi.spyOn(client, "localChange");
    await expect(
      copySelection(
        client,
        { host: "", path: "/home/me" },
        { host: "", path: "/home/me/photos" },
        [{ name: "photos", kind: "dir" }],
        false,
        [],
      ),
    ).rejects.toThrow("outside");
    expect(mkdir).not.toHaveBeenCalled();
  });
  it("queues children into the prepared directory and seals it with their transfer IDs", async () => {
    const client = fakeFiles();
    const change = vi
      .spyOn(client, "change")
      .mockResolvedValue({ id: 42, workPath: "/stage/copy" });
    const upload = vi.spyOn(client, "upload").mockResolvedValue(43);
    const seal = vi.spyOn(client, "localChange").mockResolvedValue();
    const ids: number[] = [];
    await copySelection(
      client,
      { host: "", path: "/home/me" },
      { host: "db", path: "/home/ops", session: 1 },
      [{ kind: "dir", name: "photos", mode: 0o700, modified: 1600000000 }],
      false,
      ids,
    );
    expect(change).toHaveBeenCalledWith(1, {
      kind: "transferMkdir",
      parent: "/home/ops",
      name: "photos",
      local_source: true,
      mode: 0o700,
      modified: 1600000000,
    });
    expect(upload).toHaveBeenCalledWith(1, "/home/me/photos/cat.jpg", "/stage/copy", false);
    expect(seal).toHaveBeenCalledWith({ kind: "sealDirectory", id: 42, children: [43] });
    expect(ids).toEqual([42, 43]);
  });
});

it("does not create an incomplete folder when its listing exceeded the host cap", async () => {
  const client = fakeFiles();
  vi.spyOn(client, "localList").mockRejectedValue(
    new Error("The folder contains more than 100000 entries"),
  );
  const make = vi.spyOn(client, "change");
  const queue = vi.spyOn(client, "upload");
  const ids: number[] = [];
  await expect(
    copySelection(
      client,
      { host: "", path: "/home/me" },
      { host: "db", session: 1, path: "/home/ops" },
      [{ name: "photos", kind: "dir" }],
      false,
      ids,
    ),
  ).rejects.toThrow("100000");
  expect(make).not.toHaveBeenCalled();
  expect(queue).not.toHaveBeenCalled();
  expect(ids).toEqual([]);
});

it("cancels only the incomplete subtree when preparing a nested destination fails", async () => {
  const client = fakeFiles();
  const child = { name: "ok.txt", kind: "file" as const, size: 1, modified: null, mode: null };
  vi.spyOn(client, "localList")
    .mockResolvedValueOnce({
      path: "/src/package",
      parent: "/src",
      entries: [child, { ...child, name: "nested", kind: "dir" }],
    })
    .mockResolvedValueOnce({ path: "/src/package/nested", parent: "/src/package", entries: [] });
  vi.spyOn(client, "change")
    .mockResolvedValueOnce({ id: 20, workPath: "/stage/package" })
    .mockRejectedValueOnce(new Error("Could not create nested folder"));
  vi.spyOn(client, "upload").mockResolvedValueOnce(19).mockResolvedValueOnce(21);
  const cancel = vi.spyOn(client, "cancelGroup").mockResolvedValue(2);
  const seal = vi.spyOn(client, "localChange");
  await expect(
    copySelection(
      client,
      { host: "", path: "/src" },
      { host: "db", path: "/target", session: 1 },
      [child, { kind: "dir", name: "package" }],
      false,
      [],
    ),
  ).rejects.toThrow("Could not create nested folder");
  expect(cancel).toHaveBeenCalledWith([20, 21]);
  expect(seal).not.toHaveBeenCalled();
});

it("copies regular descendants on either side of a link and retains Unix backslashes", async () => {
  const client = fakeFiles();
  vi.spyOn(client, "localList").mockResolvedValue({
    path: "/local/folder",
    parent: "/local",
    entries: [
      { kind: "file", name: "before", modified: null, size: 1, mode: null },
      { kind: "link", name: "alias", modified: null, size: null, mode: null },
      { kind: "file", name: "after\\name", modified: null, size: 1, mode: null },
    ],
  });
  vi.spyOn(client, "change").mockResolvedValue();
  const upload = vi.spyOn(client, "upload").mockResolvedValue(1);
  await copySelection(
    client,
    { host: "", path: "/local" },
    { host: "remote", session: 1, path: "/target" },
    [{ kind: "dir", name: "folder" }],
    false,
    [],
  );
  expect(upload.mock.calls.map((call) => call[1])).toEqual([
    "/local/folder/before",
    "/local/folder/after\\name",
  ]);
});

it("seals inner and empty folders before their parent and preserves file retries after close", async () => {
  const client = fakeFiles({ tickMs: 10, failOnce: ["cat.jpg"] });
  await client.localChange({ kind: "mkdir", path: "/home/me/photos/empty" });
  await client.localChange({ kind: "chmod", path: "/home/me/photos/empty", mode: 0o500 });
  const session = (await client.open("db", () => Promise.resolve({ kind: "cancel" }))).id;
  const ids: number[] = [];
  await copySelection(
    client,
    { host: "", path: "/home/me" },
    { host: "db", session, path: "/home/ops" },
    [{ kind: "dir", name: "photos", mode: 0o555 }],
    false,
    ids,
  );
  await client.close(session);
  await vi.waitFor(async () =>
    expect((await client.transfers()).find((row) => row.name === "cat.jpg")?.status.kind).toBe(
      "failed",
    ),
  );
  const listing = () => client.list(session, "/home/ops");
  expect((await listing()).entries.some((row) => row.name === "photos")).toBe(false);
  const file = (await client.transfers()).find((row) => row.name === "cat.jpg")!;
  await client.clearHistory();
  expect((await client.transfers()).find((row) => row.id === file.id)?.status.kind).toBe("failed");
  await client.retry(file.id, async () => ({ kind: "cancel" }));
  await vi.waitFor(async () =>
    expect((await listing()).entries.find((row) => row.name === "photos")?.mode).toBe(0o555),
  );
  expect(
    (await client.list(session, "/home/ops/photos")).entries.find((row) => row.name === "empty")
      ?.mode,
  ).toBe(0o500);
});

describe.each([
  ["two profiles for the same storage", "profile-b", "/data/tree/sub"],
  ["an aliased destination path", "profile-a", "/mounted-alias/sub"],
  ["matching paths on independent backends", "independent", "/data"],
])("copying with %s", (_case, host, path) => {
  it.each([false, true])(
    "reads all source folders before writing (restart: %s)",
    async (restarting) => {
      const client = fakeFiles();
      const src = { host: "profile-a", session: 1, path: "/data" };
      const dest = { host, session: 2, path };
      const folder = { kind: "dir" as const, name: "tree", size: null, modified: null, mode: null };
      const file = { ...folder, kind: "file" as const, name: "readme", size: 1 };
      const contents = new Map<string, EntryView[]>([
        ["/data", [folder]],
        ["/data/tree", [{ ...folder, name: "sub" }]],
        ["/data/tree/sub", [file]],
      ]);
      let next = 0;
      const reads: string[] = [];
      vi.spyOn(client, "list").mockImplementation(async (session, dir) => {
        expect(session).toBe(1);
        expect(next).toBe(0);
        reads.push(dir);
        const entries = contents.get(dir);
        if (!entries) throw new Error("Unexpected source path " + dir);
        return { path: dir, parent: null, entries: [...entries] };
      });
      vi.spyOn(client, "change").mockImplementation(async () => {
        next++;
        return { id: next, workPath: "/stage/" + next };
      });
      const transfer = vi.spyOn(client, "copy").mockImplementation(async () => ++next);
      vi.spyOn(client, "localChange").mockResolvedValue();
      const ids: number[] = [];
      if (restarting) {
        const group: CopyGroup = {
          host,
          path,
          name: "Destination",
          ids: [41],
          roots: [{ host: src.host, parent: src.path, name: folder.name, kind: folder.kind }],
        };
        await restartGroup(
          client,
          group,
          "fresh",
          dest,
          () => src,
          ids,
          () => {},
        );
      } else {
        await copySelection(client, src, dest, [folder], false, ids);
      }
      expect(reads).toEqual(
        restarting ? ["/data", "/data/tree", "/data/tree/sub"] : ["/data/tree", "/data/tree/sub"],
      );
      expect(transfer).toHaveBeenCalledExactlyOnceWith(
        1,
        "/data/tree/sub/readme",
        2,
        restarting ? "/stage/3" : "/stage/2",
        false,
      );
    },
  );
});

it("rejects an oversized source selection before making a destination", async () => {
  const client = fakeFiles();
  const file = { name: "item", kind: "file" as const, size: 1, modified: null, mode: null };
  vi.spyOn(client, "localList").mockResolvedValue({
    path: "/src/tree",
    parent: "/src",
    entries: Array.from({ length: 100_000 }, () => file),
  });
  const make = vi.spyOn(client, "change");
  const upload = vi.spyOn(client, "upload");
  await expect(
    copySelection(
      client,
      { host: "", path: "/src" },
      { host: "other", session: 2, path: "/dst" },
      [{ name: "tree", kind: "dir" }],
      false,
      [],
    ),
  ).rejects.toThrow("100,000");
  expect(make).not.toHaveBeenCalled();
  expect(upload).not.toHaveBeenCalled();
});

it("refuses reuse of a destination folder and never copies into an unverified staging path", async () => {
  const client = fakeFiles();
  const session = (await client.open("db", () => Promise.resolve({ kind: "cancel" }))).id;
  const source = { host: "", path: "/home/me" };
  const destination = { host: "db", session, path: "/home/ops" };
  const group: CopyGroup = {
    host: "db",
    name: "Destination",
    path: destination.path,
    ids: [1],
    roots: [{ host: "", parent: source.path, name: "notes.txt", kind: "file" }],
  };
  const upload = vi.spyOn(client, "upload");
  await expect(
    restartGroup(
      client,
      group,
      "deploy",
      destination,
      () => source,
      [],
      () => {},
    ),
  ).rejects.toThrow("exists");
  vi.spyOn(client, "change").mockResolvedValueOnce(undefined);
  await expect(
    restartGroup(
      client,
      group,
      "another",
      destination,
      () => source,
      [],
      () => {},
    ),
  ).rejects.toThrow("private staging");
  expect(upload).not.toHaveBeenCalled();
});
