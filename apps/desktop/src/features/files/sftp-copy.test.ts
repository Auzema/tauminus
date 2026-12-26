// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import type { EntryView } from "@/ipc/index.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import {
  type Location,
  type Picked,
  copyWithConflicts,
  restartGroup,
  type ChooseConflicts,
  type CopyGroup,
} from "./sftp-copy.ts";

const cancelPrompt = () => Promise.resolve({ kind: "cancel" as const });
const replace: ChooseConflicts = async (_conflicts, verify) => {
  expect(await verify(0)).toBe(true);
  return new Map([[0, "replace"]]);
};
const keepBoth = () => Promise.resolve(new Map([[0, "keepBoth" as const]]));

describe("case-only destination names", () => {
  const existing = {
    name: "REPORT.txt",
    kind: "file",
    size: 5,
    modified: 10,
    mode: 0o600,
  } as const;
  const from = { host: "", path: "/home/me" };
  const to = { host: "db", path: "/home/ops", session: 1 };
  const roots = [{ source: from, entry: { ...existing, name: "report.txt" } }];
  const found = { ...existing, name: "report.txt", canReplace: true, digest: "00".repeat(32) };

  it("requests native access to the selected file and destination before queueing", async () => {
    const client = fakeFiles();
    const authorize = vi.fn<NonNullable<typeof client.authorize>>((session) =>
      session === null
        ? Promise.resolve(17)
        : Promise.reject(new Error("Transfer access cancelled")),
    );
    client.authorize = authorize;
    const queue = vi.spyOn(client, "copyFile");
    const list = vi.spyOn(client, "list");
    await expect(
      copyWithConflicts(client, roots, to, replace, [], vi.fn(), () => true, vi.fn()),
    ).rejects.toThrow("Transfer access cancelled");
    expect(authorize).toHaveBeenNthCalledWith(1, null, ["/home/me/report.txt"], "read", null);
    expect(authorize).toHaveBeenNthCalledWith(2, 1, ["/home/ops"], "write", 17);
    expect(authorize).toHaveBeenNthCalledWith(3, null, [], "read", 17);
    expect(list).not.toHaveBeenCalled();
    expect(queue).not.toHaveBeenCalled();
  });

  it("probes and enqueues with the approved plan client", async () => {
    const client = fakeFiles();
    const scoped = fakeFiles();
    const authorize = vi.fn<NonNullable<typeof client.authorize>>(() => Promise.resolve(23));
    const forPlan = vi.fn<NonNullable<typeof client.forPlan>>(() => scoped);
    client.authorize = authorize;
    client.forPlan = forPlan;
    vi.spyOn(scoped, "list").mockResolvedValue({ path: to.path, parent: "/", entries: [existing] });
    const lookup = vi.spyOn(scoped, "existingEntries").mockResolvedValue([found]);
    const queue = vi.spyOn(scoped, "copyFile").mockResolvedValue(1);
    const unscoped = vi.spyOn(client, "copyFile");
    await copyWithConflicts(client, roots, to, replace, [], vi.fn(), () => true, vi.fn());
    expect(forPlan).toHaveBeenCalledWith(23);
    expect(lookup).toHaveBeenCalledWith(1, to.path, ["report.txt"], true);
    expect(queue).toHaveBeenCalledOnce();
    expect(unscoped).not.toHaveBeenCalled();
    expect(authorize).toHaveBeenLastCalledWith(null, [], "read", 23);
  });

  it.each([true, false])("uses the destination's case rules (alias exists: %s)", async (alias) => {
    const client = fakeFiles();
    vi.spyOn(client, "list").mockResolvedValue({ path: to.path, parent: "/", entries: [existing] });
    const lookup = vi.spyOn(client, "existingEntries").mockResolvedValue(alias ? [found] : []);
    const queue = vi.spyOn(client, "copyFile").mockResolvedValue(1);
    const choose = vi.fn<ChooseConflicts>(replace);

    await copyWithConflicts(client, roots, to, choose, [], vi.fn(), () => true, vi.fn());

    expect(lookup).toHaveBeenCalledWith(1, to.path, ["report.txt"]);
    expect(
      choose.mock.calls.map(([conflicts]) => conflicts.map((conflict) => conflict.existing)),
    ).toEqual(alias ? [[found]] : []);
    expect(queue).toHaveBeenCalledWith({
      from: null,
      to: 1,
      path: "/home/me/report.txt",
      into: to.path,
      name: "report.txt",
      replace: alias ? { digest: found.digest, size: "5", modified: "10", mode: 0o600 } : null,
    });
  });

  it("checks the spelling of a numbered Keep both name against the destination", async () => {
    const client = fakeFiles();
    vi.spyOn(client, "list").mockResolvedValue({
      path: to.path,
      parent: "/",
      entries: [existing, { ...existing, name: "REPORT (1).txt" }],
    });
    const lookup = vi
      .spyOn(client, "existingEntries")
      .mockImplementation((_session, _path, names) =>
        Promise.resolve(names.map((name) => ({ ...existing, name }))),
      );
    const queue = vi.spyOn(client, "copyFile").mockResolvedValue(1);
    await copyWithConflicts(client, roots, to, keepBoth, [], vi.fn(), () => true, vi.fn());

    expect(lookup).toHaveBeenCalledWith(1, to.path, ["report (1).txt"]);
    expect(lookup.mock.calls.filter((call) => call[3])).toHaveLength(0);
    expect(queue).toHaveBeenCalledWith(expect.objectContaining({ name: "report (2).txt" }));
  });

  it("skips an existing file without reading its contents", async () => {
    const client = fakeFiles();
    const entry = { ...existing, name: "report.txt" };
    vi.spyOn(client, "list").mockResolvedValue({ path: to.path, parent: "/", entries: [entry] });
    const lookup = vi.spyOn(client, "existingEntries").mockResolvedValue([entry]);
    const queue = vi.spyOn(client, "copyFile");
    const choose = vi.fn<ChooseConflicts>(() => Promise.resolve(new Map([[0, "skip"]])));
    await copyWithConflicts(client, roots, to, choose, [], vi.fn(), () => true, vi.fn());
    expect(lookup.mock.calls.filter((call) => call[3])).toHaveLength(0);
    expect(queue).not.toHaveBeenCalled();
  });

  it("refuses to queue a replacement when verification finds different metadata", async () => {
    const client = fakeFiles();
    vi.spyOn(client, "list").mockResolvedValue({ path: to.path, parent: "/", entries: [existing] });
    vi.spyOn(client, "existingEntries").mockImplementation(
      async (_id, _path, _names, fingerprint) => [fingerprint ? { ...found, modified: 11 } : found],
    );
    const queue = vi.spyOn(client, "copyFile");
    const choose: ChooseConflicts = async (_conflicts, verify) => {
      expect(await verify(0)).toBe(false);
      expect(queue).not.toHaveBeenCalled();
      return new Map([[0, "replace"]]);
    };
    await expect(
      copyWithConflicts(client, roots, to, choose, [], vi.fn(), () => true, vi.fn()),
    ).rejects.toThrow("destination version is unavailable");
    expect(queue).not.toHaveBeenCalled();
  });

  it("keeps the lookup version when an exact name appears after listing its case variant", async () => {
    const client = fakeFiles();
    vi.spyOn(client, "list").mockResolvedValue({ path: to.path, parent: "/", entries: [existing] });
    vi.spyOn(client, "existingEntries").mockResolvedValue([{ ...found, size: 17 }]);
    const queue = vi.spyOn(client, "copyFile").mockResolvedValue(1);
    await copyWithConflicts(client, roots, to, replace, [], vi.fn(), () => true, vi.fn());

    expect(queue).toHaveBeenCalledWith(
      expect.objectContaining({
        name: "report.txt",
        replace: { digest: found.digest, size: "17", modified: "10", mode: 0o600 },
      }),
    );
  });

  it("verifies only the first of two sources that map to the same destination", async () => {
    const client = fakeFiles();
    vi.spyOn(client, "list").mockResolvedValue({ path: to.path, parent: "/", entries: [existing] });
    const lookup = vi.spyOn(client, "existingEntries").mockResolvedValue([found]);
    const queue = vi.spyOn(client, "copyFile").mockResolvedValue(1);
    const choose: ChooseConflicts = async (conflicts, verify) => {
      expect(conflicts.map(({ canReplace }) => canReplace)).toEqual([true, false]);
      expect(await verify(1)).toBe(false);
      expect(lookup.mock.calls.filter((call) => call[3])).toHaveLength(0);
      expect(await verify(0)).toBe(true);
      return new Map([
        [0, "replace"],
        [1, "skip"],
      ]);
    };
    await copyWithConflicts(
      client,
      [...roots, ...roots],
      to,
      choose,
      [],
      vi.fn(),
      () => true,
      vi.fn(),
    );
    expect(lookup.mock.calls.filter((call) => call[3])).toEqual([
      [1, to.path, ["report.txt"], true],
    ]);
    expect(queue).toHaveBeenCalledTimes(1);
    expect(queue.mock.calls[0]?.[0].replace?.digest).toBe(found.digest);
  });

  it("discards verification if the destination changes before the fingerprint arrives", async () => {
    const client = fakeFiles();
    let current = true;
    vi.spyOn(client, "list").mockResolvedValue({ path: to.path, parent: "/", entries: [existing] });
    vi.spyOn(client, "existingEntries").mockImplementation(
      async (_id, _path, _names, fingerprint) => {
        if (fingerprint) current = false;
        return [found];
      },
    );
    const queue = vi.spyOn(client, "copyFile");
    const choose: ChooseConflicts = async (_conflicts, verify) => {
      expect(await verify(0)).toBe(false);
      expect(current).toBe(false);
      return new Map([[0, "replace"]]);
    };
    await copyWithConflicts(client, roots, to, choose, [], vi.fn(), () => current, vi.fn());
    expect(queue).not.toHaveBeenCalled();
  });

  it("numbers distinct exact spellings independently on a case-sensitive destination", async () => {
    const client = fakeFiles();
    vi.spyOn(client, "list").mockResolvedValue({
      path: to.path,
      parent: "/",
      entries: [existing, found],
    });
    const queue = vi.spyOn(client, "copyFile").mockResolvedValue(1);

    await copyWithConflicts(
      client,
      [...roots, { source: from, entry: existing }],
      to,
      () =>
        Promise.resolve(
          new Map([
            [0, "keepBoth"],
            [1, "keepBoth"],
          ]),
        ),
      [],
      vi.fn(),
      () => true,
      vi.fn(),
    );

    expect(queue.mock.calls.map(([spec]) => spec.name)).toEqual([
      "report (1).txt",
      "REPORT (1).txt",
    ]);
  });
});

async function sftpOnlyFolderCopy() {
  const client = fakeFiles({ tickMs: 1, steps: 1 });
  const session = (await client.open("db", cancelPrompt)).id;
  await client.localChange({ kind: "mkdir", path: "/home/me/photos/nested" });
  await client.localChange({
    kind: "rename",
    from: "/home/me/photos/cat.jpg",
    to: "/home/me/photos/nested/cat.jpg",
  });
  const original = client.change.bind(client);
  const mkdir = vi.spyOn(client, "change").mockImplementation((id, change) => {
    if (change.kind === "transferMkdir" && change.interactive) {
      return Promise.reject(new Error("Exclusive folder publication unavailable"));
    }
    return original(id, change);
  });
  const roots = [
    { source: { host: "", path: "/home/me" }, entry: { name: "photos", kind: "dir" as const } },
  ];
  const to = { host: "db", session, path: "/home/ops" };
  return { client, session, mkdir, roots, to };
}

describe("folder publication on an SFTP-only destination", () => {
  it("restarts into a free folder under the saved name and preserves an occupied restart target", async () => {
    const { client, session, roots, to } = await sftpOnlyFolderCopy();
    const { source, entry } = roots[0]!;
    const group: CopyGroup = {
      host: to.host,
      path: to.path,
      name: "Destination",
      ids: [1],
      roots: [{ host: source.host, parent: source.path, ...entry, targetName: "photos (1)" }],
    };
    const restart = (ids: number[]) =>
      restartGroup(client, group, "fresh", to, () => source, ids, vi.fn());
    const ids: number[] = [];
    await restart(ids);
    const received = async () =>
      (await client.list(session, "/home/ops/fresh/photos (1)/nested")).entries;
    await expect
      .poll(received)
      .toEqual([expect.objectContaining({ name: "cat.jpg", size: 48000 })]);
    const before = await received();
    const copy = vi.spyOn(client, "copyFile");
    const retried: number[] = [];
    await expect(restart(retried)).rejects.toThrow("exists");
    expect(retried).toEqual([]);
    expect(copy).not.toHaveBeenCalled();
    expect(await received()).toEqual(before);
  });

  it("publishes free root and nested folders with their file through copyWithConflicts", async () => {
    const { client, session, mkdir, roots, to } = await sftpOnlyFolderCopy();
    const choose = vi.fn<ChooseConflicts>();
    const ids: number[] = [];
    await copyWithConflicts(client, roots, to, choose, ids, vi.fn(), () => true, vi.fn());
    expect(choose).not.toHaveBeenCalled();
    expect(
      mkdir.mock.calls.map(
        ([, change]) => change.kind === "transferMkdir" && [change.name, !!change.interactive],
      ),
    ).toEqual([
      ["photos", false],
      ["nested", false],
    ]);
    await expect
      .poll(
        async () =>
          (await client.transfers()).filter(
            (row) => ids.includes(row.id) && row.status.kind === "completed",
          ).length,
      )
      .toBe(ids.length);
    expect((await client.list(session, "/home/ops/photos/nested")).entries).toEqual([
      expect.objectContaining({ name: "cat.jpg", size: 48000 }),
    ]);
  });

  it("rejects a conflicting root before queueing its children", async () => {
    const { client, session, mkdir, roots, to } = await sftpOnlyFolderCopy();
    await client.change(session, { kind: "mkdir", path: "/home/ops/photos" });
    mkdir.mockClear();
    const copy = vi.spyOn(client, "copyFile");
    const ids: number[] = [];
    await expect(
      copyWithConflicts(client, roots, to, keepBoth, ids, vi.fn(), () => true, vi.fn()),
    ).rejects.toThrow("Exclusive folder publication unavailable");
    expect(mkdir).toHaveBeenCalledExactlyOnceWith(
      session,
      expect.objectContaining({ kind: "transferMkdir", name: "photos (1)", interactive: true }),
    );
    expect(copy).not.toHaveBeenCalled();
    expect(ids).toEqual([]);
  });
});

function queueCopy(
  client: ReturnType<typeof fakeFiles>,
  source: Location,
  dest: Location,
  entries: readonly Picked[],
  ids: number[],
) {
  return copyWithConflicts(
    client,
    entries.map((entry) => ({ source, entry })),
    dest,
    async () => undefined,
    ids,
    () => {},
    () => true,
    () => {},
  );
}

describe("copying a selection", () => {
  it("enqueues two files and all the files in a folder in a single group", async () => {
    const client = fakeFiles();
    const upload = vi
      .spyOn(client, "copyFile")
      .mockResolvedValueOnce(1)
      .mockResolvedValueOnce(2)
      .mockResolvedValueOnce(3);
    const mkdir = vi
      .spyOn(client, "change")
      .mockResolvedValue({ id: 4, workPath: "/staged/photos" });
    const session = (await client.open("db", () => Promise.resolve({ kind: "cancel" }))).id;
    const ids: number[] = [];
    await queueCopy(
      client,
      { host: "", path: "/home/me" },
      { host: "db", path: "/home/ops", session },
      [
        { name: "one", kind: "file" },
        { name: "two", kind: "file" },
        { name: "photos", kind: "dir" },
      ],
      ids,
    );
    expect(ids).toEqual([1, 2, 4, 3]);
    expect(upload.mock.calls.map((args) => [args[0].path, args[0].into])).toEqual([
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
    vi.spyOn(client, "list").mockResolvedValueOnce({ path: "/empty", parent: "/", entries: [] });
    const ids: number[] = [];
    await queueCopy(
      client,
      { host: "source", session: src.id, path: "/" },
      { host: "destination", session: dst.id, path: "/home/ops" },
      [{ kind: "dir", name: "empty", mode: 0o700 }],
      ids,
    );
    const row = (await client.transfers()).find((item) => item.id === ids[0]);
    expect(row?.hosts).toEqual(["destination", "source"]);
  });
  it("rejects copying a directory into itself before creating it", async () => {
    const client = fakeFiles();
    const mkdir = vi.spyOn(client, "localChange");
    await expect(
      queueCopy(
        client,
        { host: "", path: "/home/me" },
        { host: "", path: "/home/me/photos" },
        [{ name: "photos", kind: "dir" }],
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
    await client.open("db", cancelPrompt);
    const upload = vi.spyOn(client, "copyFile").mockResolvedValue(43);
    const seal = vi.spyOn(client, "localChange").mockResolvedValue();
    const ids: number[] = [];
    await queueCopy(
      client,
      { host: "", path: "/home/me" },
      { host: "db", path: "/home/ops", session: 1 },
      [{ kind: "dir", name: "photos", mode: 0o700, modified: 1600000000 }],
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
    expect(upload).toHaveBeenCalledWith({
      from: null,
      to: 1,
      path: "/home/me/photos/cat.jpg",
      into: "/stage/copy",
      name: "cat.jpg",
      replace: null,
    });
    expect(seal).toHaveBeenCalledWith({ kind: "sealDirectory", id: 42, children: [43] });
    expect(ids).toEqual([42, 43]);
  });
});

it("stops planning before queueing a folder if its listing reports a different source", async () => {
  const client = fakeFiles();
  const folder = { name: "notes", kind: "dir" as const };
  const read = vi.spyOn(client, "list").mockResolvedValue({
    path: "/archive/notes",
    parent: "/archive",
    entries: [{ name: "readme.txt", kind: "file", size: 1, mode: null, modified: null }],
  });
  const make = vi.spyOn(client, "localChange");
  const download = vi.spyOn(client, "copyFile");
  const ids: number[] = [];

  await expect(
    queueCopy(
      client,
      { host: "db", session: 1, path: "/work" },
      { host: "", path: "/home/me" },
      [folder],
      ids,
    ),
  ).rejects.toThrow("The source folder changed");
  expect(read).toHaveBeenCalledWith(1, "/work/notes");
  expect(ids).toEqual([]);
  expect(make).not.toHaveBeenCalled();
  expect(download).not.toHaveBeenCalled();
});

it("keeps the destination untouched when restarting from a changed remote parent", async () => {
  const client = fakeFiles();
  const source = { host: "db", path: "/work", session: 1 };
  const dest = { host: "", path: "/home/me" };
  const file = { name: "notes.txt", kind: "file" as const, size: 5, mode: null, modified: null };
  const group: CopyGroup = {
    host: dest.host,
    path: dest.path,
    ids: [41],
    name: "Destination",
    roots: [{ host: source.host, parent: source.path, name: file.name, kind: file.kind }],
  };
  const read = vi.spyOn(client, "list").mockResolvedValue({
    path: "/archive",
    parent: "/",
    entries: [file],
  });
  const make = vi.spyOn(client, "localChange");
  const copy = vi.spyOn(client, "copyFile");
  const ids: number[] = [];

  await expect(
    restartGroup(client, group, "fresh", dest, () => source, ids, vi.fn()),
  ).rejects.toThrow("The source folder changed");
  expect(read).toHaveBeenCalledWith(source.session, source.path);
  expect(ids).toEqual([]);
  expect(make).not.toHaveBeenCalled();
  expect(copy).not.toHaveBeenCalled();
});

it("does not create an incomplete folder when its listing exceeded the host cap", async () => {
  const client = fakeFiles();
  vi.spyOn(client, "localList").mockRejectedValue(
    new Error("The folder contains more than 100000 entries"),
  );
  const make = vi.spyOn(client, "change");
  const queue = vi.spyOn(client, "copyFile");
  const ids: number[] = [];
  await expect(
    queueCopy(
      client,
      { host: "", path: "/home/me" },
      { host: "db", session: 1, path: "/home/ops" },
      [{ name: "photos", kind: "dir" }],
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
  vi.spyOn(client, "list").mockResolvedValue({ path: "/target", parent: null, entries: [] });
  vi.spyOn(client, "copyFile").mockResolvedValueOnce(19).mockResolvedValueOnce(21);
  const cancel = vi.spyOn(client, "cancelGroup").mockResolvedValue(2);
  const seal = vi.spyOn(client, "localChange");
  await expect(
    queueCopy(
      client,
      { host: "", path: "/src" },
      { host: "db", path: "/target", session: 1 },
      [child, { kind: "dir", name: "package" }],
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
  vi.spyOn(client, "list").mockResolvedValue({ path: "/target", parent: null, entries: [] });
  const upload = vi.spyOn(client, "copyFile").mockResolvedValue(1);
  await queueCopy(
    client,
    { host: "", path: "/local" },
    { host: "remote", session: 1, path: "/target" },
    [{ kind: "dir", name: "folder" }],
    [],
  );
  expect(upload.mock.calls.map(([spec]) => spec.path)).toEqual([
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
  await queueCopy(
    client,
    { host: "", path: "/home/me" },
    { host: "db", session, path: "/home/ops" },
    [{ kind: "dir", name: "photos", mode: 0o555 }],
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
        if (session === 2) return { path, parent: null, entries: [] };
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
      const selectedCopy = vi.spyOn(client, "copyFile").mockImplementation(async () => ++next);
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
        await queueCopy(client, src, dest, [folder], ids);
      }
      expect(reads).toEqual(
        restarting ? ["/data", "/data/tree", "/data/tree/sub"] : ["/data/tree", "/data/tree/sub"],
      );
      expect(selectedCopy.mock.calls).toEqual([
        [
          {
            from: 1,
            path: "/data/tree/sub/readme",
            to: 2,
            into: restarting ? "/stage/3" : "/stage/2",
            name: "readme",
            replace: null,
          },
        ],
      ]);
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
  const upload = vi.spyOn(client, "copyFile");
  await expect(
    queueCopy(
      client,
      { host: "", path: "/src" },
      { host: "other", session: 2, path: "/dst" },
      [{ name: "tree", kind: "dir" }],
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
  const upload = vi.spyOn(client, "copyFile");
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
  vi.spyOn(client, "change").mockResolvedValueOnce(78);
  const cleanup = vi
    .spyOn(client, "cancelGroup")
    .mockRejectedValue(new Error("Cleanup unavailable"));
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
  expect(cleanup).toHaveBeenCalledExactlyOnceWith([78]);
  expect(upload).not.toHaveBeenCalled();
});
