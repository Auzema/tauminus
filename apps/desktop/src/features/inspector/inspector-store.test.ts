// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import type { InspectorClient, BranchSnapshot } from "@/ipc/inspector.ts";
import type { FsEntryView, FsListingView } from "@/ipc/project-files.ts";
import type { ProjectView } from "@/ipc/projects.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";
import { InspectorStore, ProjectTree } from "./inspector-store.ts";
import {
  CANDIDATE_LIMIT,
  queryWork,
  flatten,
  filterLimited,
  sorted,
  createTreeIndex,
  folderCards,
  type Folder,
  type TreeIndex,
} from "./tree.ts";

const branches = (paths: readonly string[] = []): BranchSnapshot => ({
  paths: [...paths],
  maxCount: 512,
  maxPathBytes: 4096,
  maxPathsBytes: 16000,
});

const project: ProjectView = {
  id: "p",
  host: null,
  hostKnown: true,
  path: "/work",
  name: "Work",
  origin: { kind: "manual" },
  order: 0,
  home: false,
};
const entry = (
  rawName: string,
  kind: FsEntryView["kind"] = "file",
  name = rawName,
): FsEntryView => ({
  rawName,
  name,
  kind,
  size: 0,
  modified: null,
  mode: null,
  uid: null,
  gid: null,
  owner: null,
  group: null,
  sizeClass: null,
});
function fixture() {
  const rows = new Map<string, FsEntryView[]>([
    ["", [entry("src", "dir"), entry("README")]],
    ["src", [entry("a"), entry("b"), entry("c")]],
  ]);
  const saved = new Map<string, readonly string[]>();
  const client: InspectorClient = {
    context: async () => "test",
    list: vi.fn<InspectorClient["list"]>(async (_project, path) => ({
      path,
      entries: rows.get(path) ?? [],
    })),
    read: vi.fn<InspectorClient["read"]>(async () => ({
      kind: "metadataOnly" as const,
      entry: entry("README"),
      reason: "binary" as const,
    })),
    mutate: async () => 0,
    write: async () => {
      throw new Error("The tree never saves a file.");
    },
    readRange: async () => ({
      entry: entry("large"),
      bom: "none",
      offset: 0,
      length: 0,
      eof: true,
      bytes: new Uint8Array(),
    }),
    status: vi.fn<InspectorClient["status"]>(async () => ({
      branch: "main",
      skipped: 0,
      changes: ["a", "b", "c"].map((name) => ({ path: `src/${name}`, status: " M" })),
    })),
    diff: vi.fn<InspectorClient["diff"]>(async () => new Uint8Array()),
    branches: vi.fn<InspectorClient["branches"]>(async (id) => branches(saved.get(id) ?? [])),
    saveBranches: vi.fn<InspectorClient["saveBranches"]>(async (id, paths) => {
      saved.set(id, [...paths]);
    }),
    linkTarget: async (_project, path) => ({ path, directory: false }),
    reveal: vi.fn<InspectorClient["reveal"]>(async () => {}),
  };
  return { rows, saved, client };
}
/** Counts how many candidate names a query examines across all folder indexes. */
function countingNames(index: TreeIndex) {
  let gets = 0;
  const folders = new Map(
    [...index.folders].map(([path, folder]) => [
      path,
      {
        ...folder,
        index: {
          ...folder.index,
          names: new Proxy(folder.index.names, {
            get(target, prop) {
              if (typeof prop === "string" && /^\d+$/.test(prop)) gets++;
              return Reflect.get(target, prop, target) as unknown;
            },
          }),
        },
      },
    ]),
  );
  return { index: { ...index, folders }, gets: () => gets };
}
function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((r, fail) => {
    resolve = r;
    reject = fail;
  });
  return { promise, resolve, reject };
}

describe("Expand all", () => {
  it("reaches later siblings and nested directories after 201 visible children", async () => {
    const { client, rows } = fixture();
    rows.set("", [
      entry("src", "dir"),
      entry("tests", "dir"),
      entry(".private", "dir"),
      entry("loop", "link"),
    ]);
    rows.set("src", [
      ...Array.from({ length: 201 }, (_, i) => entry(String(i))),
      entry("nested", "dir"),
    ]);
    rows.set("tests", [entry("suite", "dir")]);
    const tree = new ProjectTree(project, client);
    await tree.load();
    await tree.toggle("src");
    await tree.expandAll(false);
    expect([...tree.getSnapshot().open]).toEqual(["src", "tests", "src/nested", "tests/suite"]);
    expect(vi.mocked(client.list).mock.calls.map(([, path]) => path)).toEqual([
      "",
      "src",
      "tests",
      "src/nested",
      "tests/suite",
    ]);
    await tree.expandAll(true);
    expect(tree.getSnapshot().open.has(".private")).toBe(true);
    expect(client.list).not.toHaveBeenCalledWith("p", "loop");
  });

  it("continues past a full batch without re-listing or re-saving each folder", async () => {
    const { client, rows } = fixture();
    rows.set(
      "",
      Array.from({ length: 201 }, (_, i) => entry(String(i), "dir")),
    );
    const tree = new ProjectTree(project, client);
    await tree.load();
    const notify = vi.fn<() => void>();
    tree.subscribe(notify);
    await tree.expandAll(false);
    // Publish the busy state and the batch, never every child listing.
    expect(notify).toHaveBeenCalledTimes(2);
    expect(tree.getSnapshot().expansion).toBe("partial");
    expect(tree.getSnapshot().open.size).toBe(200);
    expect(client.list).toHaveBeenCalledTimes(201);
    await tree.expandAll(false);
    expect(tree.getSnapshot().expansion).toBe("idle");
    expect(tree.getSnapshot().open.size).toBe(201);
    expect(client.list).toHaveBeenCalledTimes(202);
    await vi.waitFor(() => expect(client.saveBranches).toHaveBeenCalledTimes(2));
  });

  it.each(["collapse", "deactivate", "suspend", "dispose"] as const)(
    "stops after %s even if a listing arrives late",
    async (cancel) => {
      const { client, rows } = fixture();
      rows.set("", [entry("src", "dir"), entry("tests", "dir")]);
      const tree = new ProjectTree(project, client);
      await tree.load();
      const pending = deferred<FsListingView>();
      vi.mocked(client.list).mockReturnValueOnce(pending.promise);
      const expanding = tree.expandAll(false);
      expect(tree.getSnapshot().expansion).toBe("running");
      tree[cancel]();
      pending.resolve({ path: "src", entries: [entry("nested", "dir")] });
      await expanding;
      expect(client.list).toHaveBeenCalledTimes(2);
      expect(tree.getSnapshot().open.size).toBe(0);
      expect(
        vi.mocked(client.saveBranches).mock.calls.every(([, paths]) => paths.length === 0),
      ).toBe(true);
    },
  );

  it("respects filtered results and the saved branch limit", async () => {
    const { client, rows } = fixture();
    rows.set("", [entry("src", "dir"), entry("tests", "dir")]);
    vi.mocked(client.branches).mockResolvedValue({ ...branches(), maxCount: 1 });
    const tree = new ProjectTree(project, client);
    await tree.load();
    await tree.expandAll(false, new Set(["tests"]));
    expect([...tree.getSnapshot().open]).toEqual(["tests"]);
    await tree.expandAll(false);
    expect([...tree.getSnapshot().open]).toEqual(["tests"]);
    expect(tree.getSnapshot().notice).toContain("Open-folder limit reached");
    expect(client.list).toHaveBeenCalledTimes(2);
  });
});

describe("Inspector tree", () => {
  it("settles an explicitly requested Git refresh after hide and allows later refresh", async () => {
    const { client } = fixture();
    const pending = deferred<Awaited<ReturnType<InspectorClient["status"]>>>();
    vi.mocked(client.status).mockReturnValueOnce(pending.promise);
    const tree = new ProjectTree(project, client);
    const git = tree.git();
    tree.deactivate();
    pending.resolve({ branch: "main", changes: [], skipped: 0 });
    await git;
    expect(tree.getSnapshot().git).toBe("ready");
    await tree.load();
    await tree.git();
    expect(client.status).toHaveBeenCalledTimes(2);
  });
  it("does not let a late Git refresh overwrite a failed live-only revalidation", async () => {
    const { client } = fixture();
    const tree = new ProjectTree(project, client);
    await tree.load();
    const pending = deferred<Awaited<ReturnType<InspectorClient["status"]>>>();
    vi.mocked(client.status).mockReturnValueOnce(pending.promise);
    const git = tree.git();
    vi.mocked(client.list).mockRejectedValueOnce(
      new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
    );
    await tree.list("", true);
    pending.resolve({ branch: "main", changes: [], skipped: 0 });
    await git;
    expect(tree.getSnapshot().git).toBe("unavailable");
    expect(tree.getSnapshot().folders.get("")?.offline).toBe(true);
  });
  it("retries a root whose previous activation was cancelled while its response was pending", async () => {
    const { client } = fixture();
    const pending = deferred<FsListingView>();
    vi.mocked(client.list).mockReturnValueOnce(pending.promise);
    const tree = new ProjectTree(project, client);
    const first = tree.load();
    await vi.waitFor(() => expect(client.list).toHaveBeenCalledOnce());
    tree.deactivate();
    const next = tree.load();
    pending.resolve({ path: "", entries: [entry("old")] });
    await Promise.all([first, next]);
    expect(client.list).toHaveBeenCalledTimes(2);
    expect(tree.getSnapshot().folders.get("")?.state).toBe("ready");
    expect(
      tree
        .getSnapshot()
        .folders.get("")
        ?.entries.map((e) => e.rawName),
    ).toEqual(["src", "README"]);
  });
  it("selective filtering visits matches rather than all cached siblings", () => {
    let reads = 0;
    const entries = Array.from({ length: 5000 }, (_, i) => {
      const value = entry(`f${i}`);
      Object.defineProperty(value, "rawName", {
        get() {
          reads++;
          return `f${i}`;
        },
      });
      return value;
    });
    const folders = new Map([["", { entries, state: "ready" as const }]]);
    const index = createTreeIndex(folders, []);
    reads = 0;
    expect(flatten(folders, new Set(), false, "f4999", index)).toHaveLength(1);
    expect(reads).toBeLessThan(5);
  });
  it("indexes a newly listed folder without re-reading already indexed folders", () => {
    const reads = { a: 0, b: 0 };
    const make = (tag: "a" | "b", count: number) =>
      Array.from({ length: count }, (_, i) => {
        const value = entry(`${tag}${i}`);
        for (const key of ["rawName", "name"] as const)
          Object.defineProperty(value, key, {
            get() {
              reads[tag]++;
              return `${tag}${i}`;
            },
          });
        return value;
      });
    const first = { entries: [...make("a", 3000), entry("d", "dir")], state: "ready" as const };
    const before = new Map([["", first]]);
    createTreeIndex(before, []);
    expect(reads.a).toBeGreaterThan(0);
    reads.a = 0;
    const after = new Map([
      ["", first],
      ["d", { entries: make("b", 3000), state: "ready" as const }],
    ]);
    const index = createTreeIndex(after, []);
    expect(reads.a).toBe(0);
    expect(reads.b).toBeGreaterThan(0);
    expect(flatten(after, new Set(), false, "b2999", index)).toHaveLength(2);
    expect(reads.a).toBe(0);
  });
  it("bounds candidate work for a no-match query built from common grams", () => {
    const folders = new Map(
      Array.from({ length: 20 }, (_unused, f) => [
        f === 0 ? "" : `d${f}`,
        {
          state: "ready" as const,
          entries: Array.from({ length: 5000 }, (_, i) => entry(`abc-${f}-${i}-bcd.txt`)),
        },
      ]),
    );
    const index = createTreeIndex(folders, []);
    const counter = countingNames(index);
    const counted = counter.index;
    expect(flatten(folders, new Set(), false, "abcd", counted)).toEqual([]);
    expect(counter.gets()).toBeLessThan(10);
    expect(filterLimited(counted, "abcd", false)).toBe(false);
    expect(flatten(folders, new Set(), false, "abc-0-4999-bcd", index)).toHaveLength(1);
  });
  it("caps candidate examination across folders and reports a limited filter", () => {
    const folders = new Map(
      Array.from({ length: 5 }, (_unused, f) => [
        f === 0 ? "" : `d${f}`,
        {
          state: "ready" as const,
          entries: [
            ...(f === 0 ? [1, 2, 3, 4].map((d) => entry(`d${d}`, "dir")) : []),
            ...Array.from({ length: f === 0 ? 4996 : 5000 }, (_, i) => entry(`abcd-${f}-${i}.txt`)),
          ],
        },
      ]),
    );
    const index = createTreeIndex(folders, []);
    const counter = countingNames(index);
    const counted = counter.index;
    const rows = flatten(folders, new Set(), false, "abcd", counted);
    // Each visited folder spends one unit of the same budget as a candidate name.
    expect(rows.length).toBeGreaterThanOrEqual(CANDIDATE_LIMIT - 10);
    expect(rows.length).toBeLessThanOrEqual(CANDIDATE_LIMIT + 4);
    // Ancestor directory lookups for the (at most 4) matched folders add a few extra reads.
    expect(counter.gets()).toBeLessThanOrEqual(CANDIDATE_LIMIT + 4);
    expect(filterLimited(counted, "abcd", false)).toBe(true);
    expect(filterLimited(counted, "abcd-3-", false)).toBe(false);
  });
  it("collapsing during a reveal's pending listing does not reopen or persist the parent", async () => {
    const { client, rows, saved } = fixture();
    rows.set("", [entry("deep", "dir")]);
    rows.set("deep", [entry("file")]);
    const tree = new ProjectTree(project, client);
    await tree.load();
    const pending = deferred<FsListingView>();
    vi.mocked(client.list).mockImplementationOnce(() => pending.promise);
    const revealing = tree.reveal("deep/file");
    await vi.waitFor(() => expect(client.list).toHaveBeenCalledTimes(2));
    tree.collapse();
    pending.resolve({ path: "deep", entries: [entry("file")] });
    expect(await revealing).toBe(false);
    await vi.waitFor(() => expect(saved.get("p")).toEqual([]));
    expect([...tree.getSnapshot().open]).toEqual([]);
    expect(vi.mocked(client.saveBranches).mock.calls.every(([, paths]) => paths.length === 0)).toBe(
      true,
    );
  });
  it("collapsing during restoration's first branch listing skips queued siblings", async () => {
    const { client, rows, saved } = fixture();
    rows.set("", [entry("a", "dir"), entry("b", "dir")]);
    rows.set("a", [entry("x")]);
    rows.set("b", [entry("y")]);
    saved.set("p", ["a", "b"]);
    const tree = new ProjectTree(project, client);
    const pending = deferred<FsListingView>();
    vi.mocked(client.list).mockImplementation(async (_p, path) =>
      path === "a" ? pending.promise : { path, entries: rows.get(path) ?? [] },
    );
    const loading = tree.load();
    await vi.waitFor(() =>
      expect(vi.mocked(client.list).mock.calls.map(([, p]) => p)).toContain("a"),
    );
    tree.collapse();
    pending.resolve({ path: "a", entries: [entry("x")] });
    await loading;
    expect(vi.mocked(client.list).mock.calls.map(([, p]) => p)).not.toContain("b");
    expect([...tree.getSnapshot().open]).toEqual([]);
    expect(vi.mocked(client.saveBranches).mock.calls.every(([, paths]) => paths.length === 0)).toBe(
      true,
    );
  });
  it("does not restore late branches after Collapse all", async () => {
    const { client } = fixture();
    const reply = deferred<BranchSnapshot>();
    vi.mocked(client.branches).mockReturnValue(reply.promise);
    const tree = new ProjectTree(project, client);
    const loading = tree.load();
    tree.collapse();
    reply.resolve(branches(["src"]));
    await loading;
    expect([...tree.getSnapshot().open]).toEqual([]);
    expect(vi.mocked(client.list).mock.calls.map(([, p]) => p)).not.toContain("src");
  });
  it("revalidates a cached remote root on the next activation", async () => {
    const { client } = fixture();
    const tree = new ProjectTree({ ...project, host: "remote" }, client);
    await tree.load();
    vi.mocked(client.list).mockRejectedValueOnce(
      new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
    );
    await tree.load();
    expect(tree.getSnapshot().folders.get("")?.offline).toBe(true);
    expect(client.list).toHaveBeenCalledTimes(2);
  });
  it("never expands a denied folder merely because its name matches the filter", async () => {
    const { client } = fixture();
    const tree = new ProjectTree(project, client);
    await tree.load();
    vi.mocked(client.list).mockRejectedValueOnce(
      new SessionCommandError({ code: "not_allowed", message: "Denied" }),
    );
    await tree.toggle("src");
    const rows = flatten(tree.getSnapshot().folders, tree.getSnapshot().open, false, "src", []);
    expect(rows[0]?.open).toBe(false);
  });
  it("does not rebuild all Git aggregates when only the visible expansion changes", () => {
    let reads = 0;
    const changes = Array.from({ length: 100_000 }, (_, i) => ({
      get path() {
        reads++;
        return `src/f${i}`;
      },
      status: " M",
    }));
    const folders = new Map([["", { state: "ready" as const, entries: [entry("src", "dir")] }]]);
    flatten(folders, new Set(), false, "", changes);
    reads = 0;
    expect(flatten(folders, new Set(), false, "", changes)).toHaveLength(1);
    expect(reads).toBe(0);
  });
  it("sorts folders first case-insensitively and keeps raw names distinct", () => {
    expect(
      sorted([entry("z"), entry("b", "dir"), entry("A"), entry("a", "dir")]).map((e) => e.rawName),
    ).toEqual(["a", "b", "A", "z"]);
    const folders = new Map([
      [
        "",
        {
          state: "ready" as const,
          entries: [entry("raw1", "file", "same"), entry("raw2", "file", "same")],
        },
      ],
    ]);
    expect(flatten(folders, new Set(), false, "", []).map((r) => r.path)).toEqual(["raw1", "raw2"]);
  });
  it("mount listing never probes Git or reads files; expands once and counts all changed children", async () => {
    const { client } = fixture();
    const tree = new ProjectTree(project, client);
    await tree.load();
    await tree.toggle("src");
    await tree.toggle("src");
    expect(client.list).toHaveBeenCalledTimes(2);
    expect(client.status).not.toHaveBeenCalled();
    expect(client.read).not.toHaveBeenCalled();
    await tree.git();
    expect(
      flatten(
        tree.getSnapshot().folders,
        tree.getSnapshot().open,
        false,
        "",
        tree.getSnapshot().changes,
      )[0]?.count,
    ).toBe(3);
  });
  it("filters loaded collapsed children with ancestors, preserves expansion and hides dotfiles until asked", async () => {
    const { client, rows } = fixture();
    rows.get("src")!.push(entry(".hidden"));
    const tree = new ProjectTree(project, client);
    await tree.load();
    await tree.toggle("src");
    await tree.toggle("src");
    const before = vi.mocked(client.list).mock.calls.length;
    const state = tree.getSnapshot();
    expect(flatten(state.folders, state.open, false, "b", []).map((r) => r.path)).toEqual([
      "src",
      "src/b",
    ]);
    expect(flatten(state.folders, state.open, false, "hidden", [])).toEqual([]);
    expect(flatten(state.folders, state.open, true, "hidden", []).map((r) => r.path)).toEqual([
      "src",
      "src/.hidden",
    ]);
    expect(tree.getSnapshot().open.size).toBe(0);
    expect(client.list).toHaveBeenCalledTimes(before);
  });
  it("keeps permission-denied folders closed, retries, and retains stale rows only offline", async () => {
    const { client } = fixture();
    const tree = new ProjectTree(project, client);
    await tree.load();
    vi.mocked(client.list).mockRejectedValueOnce(
      new SessionCommandError({ code: "not_allowed", message: "Remote host: permission denied" }),
    );
    await tree.toggle("src");
    expect(tree.getSnapshot().open.has("src")).toBe(false);
    expect(tree.getSnapshot().folders.get("src")?.error).toContain("permission denied");
    await tree.toggle("src");
    expect(tree.getSnapshot().open.has("src")).toBe(true);
    vi.mocked(client.list).mockRejectedValueOnce(
      new SessionCommandError({ code: "connect_failed", message: "Listing needs a connection" }),
    );
    await tree.git();
    await tree.list("src", true);
    expect(tree.getSnapshot().git).toBe("unavailable");
    expect(tree.getSnapshot().gitReason).toContain("last known");
    expect(tree.getSnapshot().changes).toHaveLength(3);
    expect(tree.getSnapshot().folders.get("src")?.entries).toHaveLength(3);
    expect(tree.getSnapshot().folders.get("src")?.offline).toBe(true);
    vi.mocked(client.list).mockRejectedValueOnce(
      new SessionCommandError({ code: "not_allowed", message: "Denied" }),
    );
    await tree.list("src", true);
    expect(tree.getSnapshot().folders.get("src")?.entries).toEqual([]);
    expect(tree.getSnapshot().open.has("src")).toBe(true);
    expect(
      flatten(
        tree.getSnapshot().folders,
        tree.getSnapshot().open,
        false,
        "",
        tree.getSnapshot().index,
      ).find((r) => r.path === "src")?.open,
    ).toBe(false);
  });
  it("restores saved branches on a new controller and keeps project caches independent", async () => {
    const { client, saved } = fixture();
    const store = new InspectorStore(client);
    const first = store.tree(project);
    await first.load();
    await first.toggle("src");
    await vi.waitFor(() => expect(saved.get("p")).toEqual(["src"]));
    expect(store.tree({ ...project, id: "other" }).getSnapshot().open.size).toBe(0);
    expect(store.tree(project)).toBe(first);
    const restored = new InspectorStore(client).tree(project);
    await restored.load();
    expect(restored.getSnapshot().open.has("src")).toBe(true);
    expect(restored.getSnapshot().folders.get("src")?.entries).toHaveLength(3);
  });
  it("does not reopen a delayed folder after Collapse all; unrelated sibling expansions both finish", async () => {
    const { client, rows } = fixture();
    rows.get("")!.push(entry("lib", "dir"));
    const tree = new ProjectTree(project, client);
    await tree.load();
    const pending = deferred<FsListingView>();
    vi.mocked(client.list).mockImplementationOnce(() => pending.promise);
    const opening = tree.toggle("src");
    tree.collapse();
    pending.resolve({ path: "src", entries: [entry("x")] });
    await opening;
    expect(tree.getSnapshot().open.size).toBe(0);
    const pending2 = deferred<FsListingView>();
    vi.mocked(client.list).mockImplementationOnce(() => pending2.promise);
    const a = tree.toggle("lib");
    await tree.toggle("src");
    pending2.resolve({ path: "lib", entries: [] });
    await a;
    expect([...tree.getSnapshot().open].toSorted()).toEqual(["lib", "src"]);
  });
  it("rejects old endpoint replies and queued persistence after same-id repoint", async () => {
    const { client } = fixture();
    const store = new InspectorStore(client);
    const a = store.tree(project, "A");
    const pending = deferred<FsListingView>();
    vi.mocked(client.list).mockImplementationOnce(() => pending.promise);
    const load = a.list("");
    const b = store.tree(project, "B");
    await b.load();
    pending.resolve({ path: "", entries: [entry("from-A")] });
    await load;
    expect(a.getSnapshot().folders.get("")?.entries).toEqual([]);
    expect(
      b
        .getSnapshot()
        .folders.get("")
        ?.entries.some((e) => e.rawName === "from-A"),
    ).toBe(false);
  });
  it("caps each folder at 5000 without listing more while filtering", async () => {
    const { client, rows } = fixture();
    rows.set(
      "",
      Array.from({ length: 5100 }, (_, i) => entry(String(i).padStart(5, "0"))),
    );
    const tree = new ProjectTree(project, client);
    await tree.load();
    expect(tree.getSnapshot().folders.get("")?.entries).toHaveLength(5000);
    expect(tree.getSnapshot().folders.get("")?.more).toBe(100);
    expect(flatten(tree.getSnapshot().folders, new Set(), true, "05099", [])).toEqual([]);
    expect(client.list).toHaveBeenCalledTimes(1);
  });
});

const nested = () => {
  const f = fixture();
  f.rows.set("", [entry("deep", "dir")]);
  f.rows.set("deep", [entry("inner", "dir")]);
  f.rows.set("deep/inner", [entry("file")]);
  return f;
};
const manyFolders = (count: number) => {
  const folders = new Map<string, { entries: FsEntryView[]; state: "ready" }>([
    [
      "",
      {
        state: "ready",
        entries: Array.from({ length: count }, (_, i) => entry(`d${i}`, "dir")),
      },
    ],
  ]);
  for (let i = 0; i < count; i++)
    folders.set(`d${i}`, {
      state: "ready",
      entries: [entry(`alpha-${i}.txt`), entry(`beta-${i}.txt`), entry(`gamma-${i}.txt`)],
    });
  return folders;
};

describe("Inspector tree round 3", () => {
  it("Collapse all while a link target's parent listing is pending leaves the target closed and unsaved", async () => {
    const { client, rows, saved } = nested();
    const tree = new ProjectTree(project, client);
    await tree.load();
    const pending = deferred<FsListingView>();
    vi.mocked(client.list).mockImplementation(async (_p, path) =>
      path === "deep" ? pending.promise : { path, entries: rows.get(path) ?? [] },
    );
    const opening = tree.openDirectory("deep/inner");
    await vi.waitFor(() =>
      expect(vi.mocked(client.list).mock.calls.map(([, p]) => p)).toContain("deep"),
    );
    tree.collapse();
    pending.resolve({ path: "deep", entries: rows.get("deep") ?? [] });
    expect(await opening).toBe(false);
    await vi.waitFor(() => expect(saved.get("p")).toEqual([]));
    expect([...tree.getSnapshot().open]).toEqual([]);
    expect(vi.mocked(client.saveBranches).mock.calls.every(([, paths]) => paths.length === 0)).toBe(
      true,
    );
    await tree.toggle("deep");
    const state = tree.getSnapshot();
    expect([...state.open]).toEqual(["deep"]);
    expect(
      flatten(state.folders, state.open, false, "", state.index).find(
        (r) => r.path === "deep/inner",
      )?.open,
    ).toBe(false);
  });
  it("Collapse all while a link target's own listing is pending leaves the target closed and unsaved", async () => {
    const { client, rows, saved } = nested();
    const tree = new ProjectTree(project, client);
    await tree.load();
    const pending = deferred<FsListingView>();
    vi.mocked(client.list).mockImplementation(async (_p, path) =>
      path === "deep/inner" ? pending.promise : { path, entries: rows.get(path) ?? [] },
    );
    const opening = tree.openDirectory("deep/inner");
    await vi.waitFor(() =>
      expect(vi.mocked(client.list).mock.calls.map(([, p]) => p)).toContain("deep/inner"),
    );
    tree.collapse();
    pending.resolve({ path: "deep/inner", entries: rows.get("deep/inner") ?? [] });
    expect(await opening).toBe(false);
    await vi.waitFor(() => expect(saved.get("p")).toEqual([]));
    expect([...tree.getSnapshot().open]).toEqual([]);
    expect(
      vi.mocked(client.saveBranches).mock.calls.some(([, paths]) => paths.includes("deep/inner")),
    ).toBe(false);
  });
  it("openDirectory opens the parent chain and target, and never closes an already open folder", async () => {
    const { client, saved } = nested();
    const tree = new ProjectTree(project, client);
    await tree.load();
    expect(await tree.openDirectory("deep/inner")).toBe(true);
    expect(await tree.openDirectory("deep/inner")).toBe(true);
    expect([...tree.getSnapshot().open].toSorted()).toEqual(["deep", "deep/inner"]);
    await vi.waitFor(() => expect(saved.get("p")?.toSorted()).toEqual(["deep", "deep/inner"]));
  });
  it("relist resumes saved branch restoration after an offline restart", async () => {
    const { client, rows, saved } = fixture();
    rows.set("", [entry("src", "dir")]);
    rows.set("src", [entry("inner", "dir")]);
    rows.set("src/inner", [entry("leaf")]);
    saved.set("p", ["src", "src/inner"]);
    vi.mocked(client.list).mockRejectedValueOnce(
      new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
    );
    const tree = new ProjectTree(project, client);
    await tree.load();
    expect(tree.getSnapshot().folders.get("")?.offline).toBe(true);
    expect(tree.getSnapshot().folders.has("src")).toBe(false);
    expect(await tree.relist("")).toBe(true);
    const state = tree.getSnapshot();
    expect(state.folders.get("src")?.state).toBe("ready");
    expect(state.folders.get("src/inner")?.state).toBe("ready");
    expect([...state.open].toSorted()).toEqual(["src", "src/inner"]);
    expect(
      flatten(state.folders, state.open, false, "", state.index).map((r) => [r.path, r.open]),
    ).toEqual([
      ["src", true],
      ["src/inner", true],
      ["src/inner/leaf", false],
    ]);
    await tree.toggle("src");
    const closed = tree.getSnapshot();
    expect(closed.open.has("src")).toBe(false);
    expect(
      flatten(closed.folders, closed.open, false, "", closed.index).map((r) => r.path),
    ).toEqual(["src"]);
  });
});

const visits = (folders: ReturnType<typeof manyFolders>, query: string) => {
  const index = createTreeIndex(folders, []);
  queryWork.folders = 0;
  const rows = flatten(folders, new Set(), false, query, index);
  return { folders: queryWork.folders, rows };
};

describe("Inspector filter index scale", () => {
  it("an absent query visits no folders however many are cached", () => {
    const small = visits(manyFolders(64), "zzzz");
    const large = visits(manyFolders(512), "zzzz");
    expect(small).toEqual({ folders: 0, rows: [] });
    expect(large).toEqual({ folders: 0, rows: [] });
  });
  it("a name present in one folder visits only that folder and shows its ancestors", () => {
    const folders = manyFolders(512);
    const { folders: visited, rows } = visits(folders, "gamma-300.txt");
    expect(visited).toBeLessThanOrEqual(2);
    expect(rows.map((r) => r.path)).toEqual(["d300", "d300/gamma-300.txt"]);
  });
  it("matches ASCII and Unicode substrings across index key boundaries", () => {
    const names = ["File-001.txt", "FILE-002.Đỗ", "📄file-003", "Đỗ-file", ".file-004"];
    const entries = names.map((name) => entry(name));
    const folders = new Map([["", { entries, state: "ready" as const }]]);
    const index = createTreeIndex(folders, []);
    for (const query of ["F", "LE", "e-0", "file", "FILE-00", "📄fi", "02.đỗ", "Đỗ-file"]) {
      const rows = flatten(folders, new Set(), false, query, index);
      expect(rows.map((row) => row.path)).toEqual(
        names.filter(
          (name) => !name.startsWith(".") && name.toLowerCase().includes(query.toLowerCase()),
        ),
      );
    }
  });
  it("keeps the incremental gram index equal to a fresh one as listings change", () => {
    const first = manyFolders(8);
    const before = createTreeIndex(first, []);
    const next = new Map(first);
    next.set("d3", { state: "ready", entries: [entry("renamed-3.txt")] });
    next.delete("d5");
    next.set("d9", { state: "ready", entries: [entry("gamma-9.txt")] });
    const incremental = createTreeIndex(next, [], before);
    const fresh = createTreeIndex(new Map(next), []);
    for (const query of ["gamma", "renamed", "beta-3", "beta-5", "gamma-9", "alpha-3"])
      expect(flatten(next, new Set(), false, query, incremental).map((r) => r.path)).toEqual(
        flatten(next, new Set(), false, query, fresh).map((r) => r.path),
      );
  });
  it("hidden folders and entries do not spend the budget while hidden files are off", () => {
    const names = (n: number) =>
      Array.from({ length: 5000 }, (_, i) => entry(`needle.txt-${n}-${i}`));
    const folders = new Map<string, { entries: FsEntryView[]; state: "ready" }>([
      [
        "",
        {
          state: "ready",
          entries: [".a", ".b", ".c", ".d", "src"].map((name) => entry(name, "dir")),
        },
      ],
      ...[".a", ".b", ".c", ".d"].map(
        (name, n) => [name, { state: "ready" as const, entries: names(n) }] as const,
      ),
      ["src", { state: "ready" as const, entries: [entry("needle.txt")] }] as const,
    ]);
    const index = createTreeIndex(folders, []);
    expect(flatten(folders, new Set(), false, "needle.txt", index).map((r) => r.path)).toEqual([
      "src",
      "src/needle.txt",
    ]);
    expect(filterLimited(index, "needle.txt", false)).toBe(false);
    expect(filterLimited(index, "needle.txt", true)).toBe(true);
    const mixed = new Map(folders);
    mixed.set("src", {
      state: "ready",
      entries: [
        entry("needle.txt"),
        ...Array.from({ length: 4000 }, (_, i) => entry(`.needle.txt-${i}`)),
      ],
    });
    const mixedIndex = createTreeIndex(mixed, []);
    expect(filterLimited(mixedIndex, "needle.txt", false)).toBe(false);
  });
});

describe("Inspector latest review regressions", () => {
  it("prunes collapsed descendants before restart so a nested folder opens on its first click", async () => {
    const { client, saved } = nested();
    const tree = new ProjectTree(project, client);
    await tree.load();
    await tree.toggle("deep");
    await tree.toggle("deep/inner");
    await tree.toggle("deep");
    expect([...tree.getSnapshot().open]).toEqual([]);
    await vi.waitFor(() => expect(saved.get("p")).toEqual([]));
    const restarted = new ProjectTree(project, client);
    await restarted.load();
    await restarted.toggle("deep");
    await restarted.toggle("deep/inner");
    expect(restarted.getSnapshot().folders.get("deep/inner")?.state).toBe("ready");
    expect(restarted.getSnapshot().open.has("deep/inner")).toBe(true);
  });
  it("discards orphaned descendant bits from older saves", async () => {
    const { client, saved } = nested();
    saved.set("p", ["deep/inner"]);
    const tree = new ProjectTree(project, client);
    await tree.load();
    expect([...tree.getSnapshot().open]).toEqual([]);
    await tree.toggle("deep");
    await tree.toggle("deep/inner");
    expect(tree.getSnapshot().open.has("deep/inner")).toBe(true);
    expect(tree.getSnapshot().folders.get("deep/inner")?.state).toBe("ready");
  });
  it("unfiltered traversal visits visible entries only after indexing a mostly hidden listing", () => {
    let entryVisits = 0;
    const entries = Array.from({ length: 5000 }, (_, i) => {
      const raw = i === 4999 ? "visible.txt" : `.hidden-${i}`;
      return {
        ...entry(raw),
        get rawName() {
          entryVisits++;
          return raw;
        },
      };
    });
    const folders = new Map([
      ["", { entries: [entry("src", "dir")], state: "ready" as const }],
      ["src", { entries, state: "ready" as const }],
    ]);
    const index = createTreeIndex(folders, []);
    entryVisits = 0;
    expect(flatten(folders, new Set(["src"]), false, "", index).map((r) => r.path)).toEqual([
      "src",
      "src/visible.txt",
    ]);
    expect(entryVisits).toBeLessThan(5);
    expect(flatten(folders, new Set(["src"]), true, "", index)).toHaveLength(5001);
  });
});

it("collapsing an ancestor cancels a pending directory target before it can create an orphan", async () => {
  const { client, rows, saved } = nested();
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.toggle("deep");
  const pending = deferred<FsListingView>();
  vi.mocked(client.list).mockImplementationOnce(() => pending.promise);
  const opening = tree.openDirectory("deep/inner");
  await vi.waitFor(() => expect(client.list).toHaveBeenCalledWith("p", "deep/inner"));
  await tree.toggle("deep");
  pending.resolve({ path: "deep/inner", entries: rows.get("deep/inner") ?? [] });
  expect(await opening).toBe(false);
  expect([...tree.getSnapshot().open]).toEqual([]);
  await vi.waitFor(() => expect(saved.get("p")).toEqual([]));
});

it("a failed parent retains expansion intent and Retry restores descendants without manual reopening", async () => {
  const { client, saved, rows } = nested();
  rows.get("")!.push(entry("sibling", "dir"));
  saved.set("p", ["deep", "deep/inner"]);
  const original = vi.mocked(client.list).getMockImplementation()!;
  vi.mocked(client.list).mockImplementation(async (id, path) => {
    if (path === "deep") throw new Error("Temporarily denied");
    return original(id, path);
  });
  const tree = new ProjectTree(project, client);
  await tree.load();
  expect([...tree.getSnapshot().open]).toEqual(["deep", "deep/inner"]);
  for (const query of ["", "deep"]) {
    const state = tree.getSnapshot();
    expect(
      flatten(state.folders, state.open, false, query, state.index).find((r) => r.path === "deep")
        ?.open,
    ).toBe(false);
  }
  const deniedRequests = vi
    .mocked(client.list)
    .mock.calls.filter(([, path]) => path === "deep").length;
  await tree.toggle("sibling");
  await vi.waitFor(() =>
    expect(saved.get("p")?.toSorted()).toEqual(["deep", "deep/inner", "sibling"]),
  );
  expect(vi.mocked(client.list).mock.calls.filter(([, path]) => path === "deep")).toHaveLength(
    deniedRequests,
  );
  vi.mocked(client.list).mockImplementation(original);
  // Matches the Inspector Retry action: one toggle must reopen the whole saved subtree.
  await tree.toggle("deep");
  expect(tree.getSnapshot().folders.get("deep/inner")?.state).toBe("ready");
  const recovered = tree.getSnapshot();
  expect(
    flatten(recovered.folders, recovered.open, false, "", recovered.index).find(
      (r) => r.path === "deep/inner",
    )?.open,
  ).toBe(true);
  await tree.toggle("sibling");
  await vi.waitFor(() => expect(saved.get("p")).toEqual(["deep", "deep/inner"]));
  const restarted = new ProjectTree(project, client);
  await restarted.load();
  expect(restarted.getSnapshot().folders.get("deep/inner")?.state).toBe("ready");
  expect(restarted.getSnapshot().open.has("deep/inner")).toBe(true);
});

it("an intent captured before a hide stays cancelled after reopening", async () => {
  const { client } = fixture();
  const tree = new ProjectTree(project, client);
  await tree.load();
  const current = tree.captureIntent();
  tree.deactivate();
  await tree.load();
  expect(current()).toBe(false);
  expect(await tree.openDirectory("src", current)).toBe(false);
  expect(tree.getSnapshot().open.size).toBe(0);
});

it("collapsing one branch preserves unrelated restoration and pending expansions", async () => {
  const { client, saved, rows } = fixture();
  rows.set(
    "",
    ["a", "b", "c"].map((name) => entry(name, "dir")),
  );
  for (const name of ["a", "b", "c"]) rows.set(name, [entry("leaf")]);
  saved.set("p", ["a", "b", "c"]);
  const pending = deferred<FsListingView>();
  vi.mocked(client.list).mockImplementation(async (_p, path) =>
    path === "b" ? pending.promise : { path, entries: rows.get(path) ?? [] },
  );
  const tree = new ProjectTree(project, client);
  const loading = tree.load();
  await vi.waitFor(() => expect(client.list).toHaveBeenCalledWith("p", "b"));
  await tree.toggle("a");
  pending.resolve({ path: "b", entries: rows.get("b")! });
  await loading;
  expect([...tree.getSnapshot().open].toSorted()).toEqual(["b", "c"]);
  expect(tree.getSnapshot().folders.get("c")?.state).toBe("ready");
  await tree.toggle("c");
  expect(tree.getSnapshot().open.has("c")).toBe(false);
  const token = tree.captureIntent();
  await tree.toggle("b");
  expect(token("c")).toBe(true);
  expect(token("b/leaf")).toBe(false);
});

it("collapsing a folder does not cancel another folder's pending user expansion", async () => {
  const { client, rows } = fixture();
  rows.set("", [entry("a", "dir"), entry("b", "dir")]);
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.toggle("a");
  const pending = deferred<FsListingView>();
  vi.mocked(client.list).mockReturnValueOnce(pending.promise);
  const opening = tree.toggle("b");
  await tree.toggle("a");
  pending.resolve({ path: "b", entries: [entry("leaf")] });
  await opening;
  expect([...tree.getSnapshot().open]).toEqual(["b"]);
});

it("a cancelled old toggle cannot clear the first new expansion after hide and reopen", async () => {
  const { client } = fixture();
  const tree = new ProjectTree(project, client);
  await tree.load();
  const old = deferred<FsListingView>();
  vi.mocked(client.list).mockReturnValueOnce(old.promise);
  const first = tree.toggle("src");
  tree.deactivate();
  await tree.load();
  const next = tree.toggle("src");
  old.resolve({ path: "src", entries: [entry("obsolete")] });
  await Promise.all([first, next]);
  expect(tree.getSnapshot().open.has("src")).toBe(true);
  expect(
    tree
      .getSnapshot()
      .folders.get("src")
      ?.entries.map((e) => e.rawName),
  ).toEqual(["a", "b", "c"]);
});

it("retains saved nested expansion intent through a temporary root failure, Retry, and later saves", async () => {
  const { client, saved, rows } = nested();
  rows.get("")!.push(entry("sibling", "dir"));
  rows.set("sibling", [entry("other")]);
  saved.set("p", ["deep", "deep/inner"]);
  vi.mocked(client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "not_allowed", message: "Temporary permission failure" }),
  );
  const tree = new ProjectTree(project, client);
  await tree.load();
  expect(tree.getSnapshot().folders.get("")?.state).toBe("failed");
  expect([...tree.getSnapshot().open]).toEqual(["deep", "deep/inner"]);
  expect(client.saveBranches).not.toHaveBeenCalled();
  expect(await tree.relist("")).toBe(true);
  expect(tree.getSnapshot().folders.get("deep/inner")?.state).toBe("ready");
  expect([...tree.getSnapshot().open]).toEqual(["deep", "deep/inner"]);
  await tree.toggle("sibling");
  await vi.waitFor(() =>
    expect(saved.get("p")?.toSorted()).toEqual(["deep", "deep/inner", "sibling"]),
  );
  const restarted = new ProjectTree(project, client);
  await restarted.load();
  expect(restarted.getSnapshot().folders.get("deep/inner")?.state).toBe("ready");
  expect(restarted.getSnapshot().open.has("deep/inner")).toBe(true);
});

it("Files refresh preserves descendants behind an unavailable ancestor through later save and Retry", async () => {
  const { client, saved, rows } = nested();
  rows.set("deep/inner", [entry("more", "dir")]);
  rows.set("deep/inner/more", [entry("leaf")]);
  rows.get("")!.push(entry("sibling", "dir"));
  saved.set("p", ["deep", "deep/inner", "deep/inner/more"]);
  const tree = new ProjectTree(project, client);
  await tree.load();
  const original = vi.mocked(client.list).getMockImplementation()!;
  vi.mocked(client.list)
    .mockClear()
    .mockImplementation(async (id, path) => {
      if (path === "deep") throw new Error("Temporarily denied");
      return original(id, path);
    });
  await tree.refresh();
  expect([...tree.getSnapshot().open]).toEqual(["deep", "deep/inner", "deep/inner/more"]);
  expect(vi.mocked(client.list).mock.calls.map(([, path]) => path)).toEqual(["", "deep"]);
  await tree.toggle("sibling");
  await vi.waitFor(() =>
    expect(saved.get("p")).toEqual(["deep", "deep/inner", "deep/inner/more", "sibling"]),
  );
  vi.mocked(client.list).mockImplementation(original);
  await tree.toggle("deep");
  const state = tree.getSnapshot();
  expect(
    flatten(state.folders, state.open, false, "", state.index).find(
      (r) => r.path === "deep/inner/more",
    )?.open,
  ).toBe(true);
  const restarted = new ProjectTree(project, client);
  await restarted.load();
  expect(restarted.getSnapshot().open.has("deep/inner/more")).toBe(true);
  expect(restarted.getSnapshot().folders.get("deep/inner/more")?.state).toBe("ready");
});

it.each(["", "deep"])(
  "Refresh invalidates warm descendants when %s cannot be reverified",
  async (failedPath) => {
    const { client, rows, saved } = nested();
    saved.set("p", ["deep", "deep/inner"]);
    rows.set("deep/inner", [entry("before.txt")]);
    const tree = new ProjectTree(project, client);
    await tree.load();
    const original = vi.mocked(client.list).getMockImplementation()!;
    const oldReply = deferred<FsListingView>();
    vi.mocked(client.list).mockReturnValueOnce(oldReply.promise);
    const old = tree.list("deep/inner", true);
    rows.set("deep/inner", [entry("after.txt")]);
    vi.mocked(client.list).mockImplementation(async (id, path) => {
      if (path === failedPath) throw new Error("Temporarily denied");
      return original(id, path);
    });
    await tree.refresh();
    expect(tree.getSnapshot().folders.get("deep/inner")?.state).toBe("stale");
    oldReply.resolve({ path: "deep/inner", entries: [entry("obsolete.txt")] });
    expect(await old).toBe(false);
    expect(tree.getSnapshot().folders.get("deep/inner")?.state).toBe("stale");
    vi.mocked(client.list).mockImplementation(original);
    if (failedPath) await tree.toggle(failedPath);
    else await tree.relist("");
    expect(
      tree
        .getSnapshot()
        .folders.get("deep/inner")
        ?.entries.map((e) => e.rawName),
    ).toEqual(["after.txt"]);
    expect([...tree.getSnapshot().open]).toEqual(["deep", "deep/inner"]);
  },
);

it("enforces authoritative count limits and saves the complete boundary set across restart", async () => {
  const { client, rows, saved } = fixture();
  const paths = Array.from({ length: 513 }, (_, i) => `d${i}`);
  rows.set(
    "",
    paths.map((path) => entry(path, "dir")),
  );
  saved.set("p", paths.slice(0, 511));
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.toggle(paths[511]!);
  await tree.toggle(paths[512]!);
  expect(tree.getSnapshot().open.size).toBe(512);
  expect(tree.getSnapshot().notice).toContain("at most 512 folders");
  await vi.waitFor(() => expect(saved.get("p")?.length).toBe(512));
  const restarted = new ProjectTree(project, client);
  await restarted.load();
  expect([...restarted.getSnapshot().open]).toEqual(paths.slice(0, 512));
  await restarted.toggle(paths[0]!);
  await restarted.toggle(paths[512]!);
  expect(restarted.getSnapshot().open.has(paths[512]!)).toBe(true);
});

it("enforces the exact UTF-8 JSON path-array budget without dropping existing branches", async () => {
  const { client, rows, saved } = fixture();
  const names = ['é"folder', "next", "x"];
  const limit = new TextEncoder().encode(JSON.stringify(names.slice(0, 2))).length;
  vi.mocked(client.branches).mockImplementation(async (id) => ({
    ...branches(saved.get(id) ?? []),
    maxPathsBytes: limit,
  }));
  rows.set(
    "",
    names.map((path) => entry(path, "dir")),
  );
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.toggle(names[0]!);
  await tree.toggle(names[1]!);
  await tree.toggle(names[2]!);
  expect([...tree.getSnapshot().open]).toEqual(names.slice(0, 2));
  expect(tree.getSnapshot().notice).toContain(`${limit} bytes for the saved path list`);
  await vi.waitFor(() => expect(saved.get("p")).toEqual(names.slice(0, 2)));
  const restarted = new ProjectTree(project, client);
  await restarted.load();
  expect([...restarted.getSnapshot().open]).toEqual(names.slice(0, 2));
  expect(await restarted.openDirectory(names[2]!)).toBe(false);
  expect(await restarted.reveal(`${names[2]!}/file`)).toBe(false);
  expect([...restarted.getSnapshot().open]).toEqual(names.slice(0, 2));
});

it("rejects an over-budget multi-parent reveal atomically when another expansion fills the remaining slots", async () => {
  const { client, rows, saved } = nested();
  rows.get("")!.push(entry("sibling", "dir"));
  vi.mocked(client.branches).mockResolvedValue({ ...branches(), maxCount: 2 });
  const tree = new ProjectTree(project, client);
  await tree.load();
  const original = vi.mocked(client.list).getMockImplementation()!;
  const pending = deferred<FsListingView>();
  vi.mocked(client.list).mockImplementation(async (id, path) =>
    path === "deep/inner" ? pending.promise : original(id, path),
  );
  const opening = tree.openDirectory("deep/inner");
  await vi.waitFor(() => expect(client.list).toHaveBeenCalledWith("p", "deep/inner"));
  await tree.toggle("sibling");
  pending.resolve({ path: "deep/inner", entries: [entry("leaf")] });
  expect(await opening).toBe(false);
  expect([...tree.getSnapshot().open]).toEqual(["sibling"]);
  await vi.waitFor(() => expect(saved.get("p")).toEqual(["sibling"]));
});

it("enforces the per-path UTF-8 boundary alongside the aggregate budget", async () => {
  const { client, rows, saved } = fixture();
  const boundary = "a".repeat(4096);
  rows.set("", [entry(boundary, "dir"), entry(`${boundary}x`, "dir")]);
  vi.mocked(client.branches).mockResolvedValue({ ...branches(), maxPathsBytes: 20000 });
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.toggle(boundary);
  await tree.toggle(`${boundary}x`);
  expect([...tree.getSnapshot().open]).toEqual([boundary]);
  expect(tree.getSnapshot().notice).toContain("4096 UTF-8 bytes per path");
  await vi.waitFor(() => expect(saved.get("p")).toEqual([boundary]));
});

it("retries reading authoritative limits on a later activation after the initial snapshot request failed", async () => {
  const { client } = fixture();
  vi.mocked(client.branches).mockRejectedValueOnce(new Error("Unavailable"));
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.toggle("src");
  expect(tree.getSnapshot().open.has("src")).toBe(true);
  expect(client.saveBranches).not.toHaveBeenCalled();
  await tree.load();
  expect(tree.getSnapshot().open.has("src")).toBe(true);
  expect(client.branches).toHaveBeenCalledTimes(2);
});

it("a transient snapshot failure does not consume saved restoration before hide and reopen", async () => {
  const { client, saved, rows } = nested();
  rows.get("")!.push(entry("sibling", "dir"));
  saved.set("p", ["deep", "deep/inner"]);
  vi.mocked(client.branches).mockRejectedValueOnce(new Error("Unavailable"));
  const tree = new ProjectTree(project, client);
  await tree.load();
  expect(tree.getSnapshot().open.size).toBe(0);
  tree.deactivate();
  await tree.load();
  expect(tree.getSnapshot().folders.get("deep/inner")?.state).toBe("ready");
  await tree.toggle("sibling");
  await vi.waitFor(() => expect(saved.get("p")).toEqual(["deep", "deep/inner", "sibling"]));
});

it("opening a cached filtered descendant persists its ancestor chain for restart", async () => {
  const { client, saved } = nested();
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.openDirectory("deep/inner");
  await tree.toggle("deep");
  const state = tree.getSnapshot();
  expect(
    flatten(state.folders, state.open, false, "inner", state.index).map((r) => r.path),
  ).toEqual(["deep", "deep/inner"]);
  await tree.toggle("deep/inner");
  await vi.waitFor(() => expect(saved.get("p")).toEqual(["deep", "deep/inner"]));
  const restarted = new ProjectTree(project, client);
  await restarted.load();
  expect([...restarted.getSnapshot().open]).toEqual(["deep", "deep/inner"]);
});

it("Refresh before the initial snapshot resolves does not consume saved restoration", async () => {
  const { client, rows, saved } = nested();
  rows.get("")!.push(entry("sibling", "dir"));
  saved.set("p", ["deep", "deep/inner"]);
  const snapshot = deferred<BranchSnapshot>();
  vi.mocked(client.branches).mockReturnValueOnce(snapshot.promise);
  const tree = new ProjectTree(project, client);
  const loading = tree.load();
  await tree.refresh();
  snapshot.resolve(branches(saved.get("p")));
  await loading;
  expect([...tree.getSnapshot().open]).toEqual(["deep", "deep/inner"]);
  expect(tree.getSnapshot().folders.get("deep/inner")?.state).toBe("ready");
  await tree.toggle("sibling");
  await vi.waitFor(() => expect(saved.get("p")).toEqual(["deep", "deep/inner", "sibling"]));
});

it("allows session-only browse, reveal and links while saved preferences stay unread, without writing", async () => {
  const { client } = nested();
  vi.mocked(client.branches).mockRejectedValue(new Error("Database unavailable"));
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.toggle("deep");
  expect(await tree.reveal("deep/inner/leaf")).toBe(true);
  expect(await tree.openDirectory("deep/inner")).toBe(true);
  expect([...tree.getSnapshot().open]).toEqual(["deep", "deep/inner"]);
  expect(tree.getSnapshot().notice).toContain("this session only");
  tree.collapse();
  await tree.load();
  expect(client.saveBranches).not.toHaveBeenCalled();
});

it("merges unread session changes after recovery while preserving unseen saved paths and explicit subtree collapse", async () => {
  const { client, rows, saved } = nested();
  rows.get("")!.push(entry("other", "dir"), entry("sibling", "dir"));
  saved.set("p", ["deep", "deep/inner", "other"]);
  vi.mocked(client.branches).mockRejectedValueOnce(new Error("Database unavailable"));
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.openDirectory("deep/inner");
  await tree.toggle("deep");
  await tree.toggle("sibling");
  expect(client.saveBranches).not.toHaveBeenCalled();
  await tree.load();
  expect([...tree.getSnapshot().open]).toEqual(["other", "sibling"]);
  await vi.waitFor(() => expect(saved.get("p")).toEqual(["other", "sibling"]));
});

it("restores the valid saved set with an explicit notice if session-only openings exceed recovered limits", async () => {
  const { client, rows, saved } = nested();
  rows.get("")!.push(entry("other", "dir"));
  saved.set("p", ["other"]);
  vi.mocked(client.branches)
    .mockRejectedValueOnce(new Error("Database unavailable"))
    .mockImplementation(async (id) => ({ ...branches(saved.get(id)), maxCount: 1 }));
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.openDirectory("deep/inner");
  expect(client.saveBranches).not.toHaveBeenCalled();
  await tree.load();
  expect([...tree.getSnapshot().open]).toEqual(["other"]);
  expect(tree.getSnapshot().notice).toContain("Session-only open folders exceeded");
  await vi.waitFor(() => expect(saved.get("p")).toEqual(["other"]));
});

it("preserves explicit unread Collapse all and later local openings when preferences recover", async () => {
  const { client, rows, saved } = nested();
  rows.get("")!.push(entry("other", "dir"));
  saved.set("p", ["other"]);
  vi.mocked(client.branches).mockRejectedValueOnce(new Error("Database unavailable"));
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.toggle("deep");
  tree.collapse();
  await tree.toggle("deep");
  expect(client.saveBranches).not.toHaveBeenCalled();
  await tree.load();
  expect([...tree.getSnapshot().open]).toEqual(["deep"]);
  await vi.waitFor(() => expect(saved.get("p")).toEqual(["deep"]));
});

it("keeps expanded offline cache visible and collapsible, then revalidates it after reconnect", async () => {
  const { client, rows, saved } = nested();
  saved.set("p", ["deep", "deep/inner"]);
  const tree = new ProjectTree(project, client);
  await tree.load();
  vi.mocked(client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await tree.refresh();
  const offline = tree.getSnapshot();
  expect(offline.folders.get("")?.offline).toBe(true);
  expect(
    flatten(offline.folders, offline.open, false, "", offline.index).map((r) => r.path),
  ).toEqual(["deep", "deep/inner", "deep/inner/file"]);
  await tree.toggle("deep");
  expect(tree.getSnapshot().open.size).toBe(0);
  rows.set("deep/inner", [entry("after.txt")]);
  await tree.relist("");
  const online = tree.getSnapshot();
  expect(flatten(online.folders, online.open, false, "file", online.index)).toEqual([]);
  await tree.toggle("deep");
  await tree.toggle("deep/inner");
  expect(
    tree
      .getSnapshot()
      .folders.get("deep/inner")
      ?.entries.map((e) => e.rawName),
  ).toEqual(["after.txt"]);
});

it("successful Refresh excludes stale collapsed caches from matching and synthetic ancestors", async () => {
  const { client } = nested();
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.openDirectory("deep/inner");
  await tree.toggle("deep");
  await tree.refresh();
  const state = tree.getSnapshot();
  expect(flatten(state.folders, state.open, false, "file", state.index)).toEqual([]);
  expect(
    flatten(state.folders, state.open, false, "deep", state.index).map((r) => [r.path, r.open]),
  ).toEqual([["deep", false]]);
});

it("an offline Refresh cannot resurrect a collapsed cache invalidated by an earlier online Refresh", async () => {
  const { client } = nested();
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.openDirectory("deep/inner");
  await tree.toggle("deep");
  await tree.refresh();
  let state = tree.getSnapshot();
  expect(flatten(state.folders, state.open, false, "file", state.index)).toEqual([]);
  vi.mocked(client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await tree.refresh();
  state = tree.getSnapshot();
  expect(state.folders.get("")?.offline).toBe(true);
  expect(flatten(state.folders, state.open, false, "file", state.index)).toEqual([]);
  expect(flatten(state.folders, state.open, false, "", state.index).map((r) => r.path)).toEqual([
    "deep",
  ]);
});

it("a ready descendant behind a denied ancestor cannot create synthetic filter rows", async () => {
  const folders = new Map([
    ["", { entries: [entry("deep", "dir")], state: "ready" as const }],
    ["deep", { entries: [], state: "failed" as const }],
    ["deep/inner", { entries: [entry("needle.txt")], state: "ready" as const }],
  ]);
  const index = createTreeIndex(folders, []);
  expect(flatten(folders, new Set(["deep", "deep/inner"]), false, "needle", index)).toEqual([]);
  expect(
    flatten(folders, new Set(["deep"]), false, "deep", index).map((r) => [r.path, r.open]),
  ).toEqual([["deep", false]]);
});

it("remote hide, offline reopen and reconnect cannot reuse a collapsed cached listing", async () => {
  const { client, rows } = nested();
  const tree = new ProjectTree({ ...project, host: "saved" }, client);
  await tree.load();
  await tree.openDirectory("deep/inner");
  await tree.toggle("deep");
  rows.set("deep/inner", [entry("after.txt")]);
  tree.deactivate();
  vi.mocked(client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await tree.load();
  expect(tree.getSnapshot().folders.get("deep")?.state).toBe("stale");
  // This previously verified cache may be shown offline, but must still be revalidated online.
  expect(tree.getSnapshot().folders.get("deep")?.offline).toBe(true);
  await tree.relist("");
  await tree.toggle("deep");
  await tree.toggle("deep/inner");
  expect(
    tree
      .getSnapshot()
      .folders.get("deep/inner")
      ?.entries.map((e) => e.rawName),
  ).toEqual(["after.txt"]);
});

it("offline Refresh preserves eligible cached filter-expanded listings without changing saved open bits", async () => {
  const { client, rows } = nested();
  rows.set("deep/inner", [entry("needle.txt")]);
  const tree = new ProjectTree(project, client);
  await tree.load();
  await tree.openDirectory("deep/inner");
  await tree.toggle("deep");
  const before = tree.getSnapshot();
  const filtered = flatten(before.folders, before.open, false, "needle", before.index);
  expect(filtered.map((r) => r.path)).toEqual(["deep", "deep/inner", "deep/inner/needle.txt"]);
  vi.mocked(client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await tree.refresh();
  const offline = tree.getSnapshot();
  expect(
    flatten(offline.folders, offline.open, false, "needle", offline.index).map((r) => r.path),
  ).toEqual(filtered.map((r) => r.path));
  expect(offline.folders.get("deep/inner")?.offline).toBe(true);
  expect(offline.open.size).toBe(0);
});

it.each(["failed", "obsolete success"])(
  "Refresh carries verified caches across a pending Reconnect with %s reply",
  async (reply) => {
    const { client, rows } = fixture();
    rows.set("", [
      entry("src", "dir"),
      entry("closed", "dir"),
      entry("unlisted", "dir"),
      entry("revoked", "dir"),
    ]);
    rows.set("closed", [entry("cached-closed")]);
    rows.set("revoked", [entry("revoked-secret")]);
    const tree = new ProjectTree({ ...project, host: "saved" }, client);
    await tree.load();
    await tree.toggle("src");
    await tree.toggle("closed");
    await tree.toggle("closed");
    await tree.toggle("revoked");
    vi.mocked(client.list).mockRejectedValueOnce(new Error("Permission denied"));
    await tree.relist("revoked");
    const disconnected = new SessionCommandError({
      code: "connect_failed",
      message: "Disconnected",
    });
    vi.mocked(client.list).mockRejectedValueOnce(disconnected);
    await tree.refresh();
    const reconnectListing = deferred<FsListingView>();
    const refreshListing = deferred<FsListingView>();
    vi.mocked(client.list)
      .mockReturnValueOnce(reconnectListing.promise)
      .mockReturnValueOnce(refreshListing.promise);
    const reconnect = tree.relist("");
    expect(tree.getSnapshot().folders.get("")?.state).toBe("loading");
    const refresh = tree.refresh();
    if (reply === "failed") reconnectListing.reject(disconnected);
    else reconnectListing.resolve({ path: "", entries: [entry("obsolete")] });
    await reconnect;
    await vi.waitFor(() =>
      expect(vi.mocked(client.list).mock.results.at(-1)?.value).toBe(refreshListing.promise),
    );
    refreshListing.reject(disconnected);
    await refresh;
    const state = tree.getSnapshot();
    expect(state.folders.get("")?.entries.map((e) => e.rawName)).toEqual([
      "closed",
      "revoked",
      "src",
      "unlisted",
    ]);
    expect(state.folders.get("src")?.offline).toBe(true);
    expect(state.folders.get("closed")?.offline).toBe(true);
    expect(state.folders.get("revoked")?.offline).not.toBe(true);
    expect(state.folders.has("unlisted")).toBe(false);
    expect([...state.folders.values()].some((folder) => folder.state === "loading")).toBe(false);
    expect(
      flatten(state.folders, state.open, false, "cached", state.index).map((row) => row.path),
    ).toEqual(["closed", "closed/cached-closed"]);
    expect(state.open.has("src")).toBe(true);
    expect(state.open.has("closed")).toBe(false);

    // Online removal revokes the old listing, including after another disconnect.
    rows.set("", [entry("src", "dir"), entry("closed", "file")]);
    await tree.relist("");
    vi.mocked(client.list).mockRejectedValueOnce(disconnected);
    await tree.refresh();
    const removed = tree.getSnapshot();
    expect(flatten(removed.folders, removed.open, false, "cached", removed.index)).toEqual([]);
    expect(removed.folders.get("closed")?.offline).not.toBe(true);
  },
);

it.each(["", "a", "a/inner"])(
  "partial Refresh caches the latest proofs and stops exactly at offline %s",
  async (failed) => {
    const { client, rows, saved } = fixture();
    rows.set(
      "",
      ["a", "z", "cold", "removed", "retyped", "denied"].map((name) => entry(name, "dir")),
    );
    rows.set("a", [entry("inner", "dir"), entry("old-parent")]);
    rows.set("a/inner", [entry("old-leaf")]);
    for (const name of ["z", "cold", "removed", "retyped", "denied"])
      rows.set(name, [entry(`old-${name}`)]);
    const tree = new ProjectTree({ ...project, host: "saved" }, client);
    await tree.load();
    await tree.openDirectory("a/inner");
    await tree.toggle("z");
    await Promise.all(["cold", "removed", "retyped", "denied"].map((path) => tree.list(path)));
    vi.mocked(client.list).mockRejectedValueOnce(new Error("Permission denied"));
    await tree.list("denied", true);
    await vi.waitFor(() => expect(saved.get("p")).toEqual(["a", "a/inner", "z"]));
    const obsolete = deferred<FsListingView>();
    vi.mocked(client.list).mockReturnValueOnce(obsolete.promise);
    const oldRequest = tree.list("removed", true);
    const original = vi.mocked(client.list).getMockImplementation()!;
    rows.set("", [
      entry("a", "dir"),
      entry("z", "dir"),
      entry("cold", "dir"),
      entry("retyped"),
      entry("denied", "dir"),
      entry("new-root"),
    ]);
    rows.set("a", [entry("inner", "dir"), entry("new-parent")]);
    rows.set("z", [entry("new-z")]);
    rows.set("a/inner", [entry("new-leaf")]);
    vi.mocked(client.list)
      .mockImplementation(async (id, path) => {
        if (path === failed)
          throw new SessionCommandError({ code: "connect_failed", message: "Disconnected" });
        return original(id, path);
      })
      .mockClear();
    const saves = vi.mocked(client.saveBranches).mock.calls.length;
    await tree.refresh();
    obsolete.resolve({ path: "removed", entries: [entry("obsolete-secret")] });
    await oldRequest;
    const state = tree.getSnapshot();
    const expectedCalls =
      failed === "" ? [""] : failed === "a" ? ["", "a"] : ["", "a", "z", "a/inner"];
    expect(vi.mocked(client.list).mock.calls.map(([, path]) => path)).toEqual(expectedCalls);
    expect(client.status).not.toHaveBeenCalled();
    expect(state.folders.get(failed)?.state).toBe("failed");
    expect(state.folders.get("")?.entries.some((e) => e.rawName === "new-root")).toBe(
      failed !== "",
    );
    expect(state.folders.get("a")?.entries.some((e) => e.rawName === "new-parent")).toBe(
      failed === "a/inner",
    );
    expect(state.folders.get("z")?.entries.map((e) => e.rawName)).toEqual([
      failed === "a/inner" ? "new-z" : "old-z",
    ]);
    expect(state.folders.get("a/inner")?.entries.map((e) => e.rawName)).toEqual(["old-leaf"]);
    for (const path of ["", "a", "a/inner", "z", "cold"])
      expect(state.folders.get(path)?.offline).toBe(true);
    expect(
      flatten(state.folders, state.open, false, "old-cold", state.index).map((r) => r.path),
    ).toEqual(["cold", "cold/old-cold"]);
    expect(state.folders.get("denied")?.offline).not.toBe(true);
    expect(state.folders.get("removed")?.offline ?? false).toBe(failed === "");
    expect(state.folders.get("retyped")?.offline ?? false).toBe(failed === "");
    expect(
      flatten(state.folders, state.open, false, "old-removed", state.index).map((r) => r.path),
    ).toEqual(failed === "" ? ["removed", "removed/old-removed"] : []);
    expect(
      flatten(state.folders, state.open, false, "old-retyped", state.index).map((r) => r.path),
    ).toEqual(failed === "" ? ["retyped", "retyped/old-retyped"] : []);
    expect(flatten(state.folders, state.open, false, "obsolete-secret", state.index)).toEqual([]);
    expect([...state.open]).toEqual(["a", "a/inner", "z"]);
    expect(saved.get("p")).toEqual(["a", "a/inner", "z"]);
    expect(client.saveBranches).toHaveBeenCalledTimes(saves);
  },
);

it.each(["root missing", "root retyped", "inner missing", "collapse"])(
  "child Reconnect stops without reopening after %s",
  async (kind) => {
    const { client, rows, saved } = fixture();
    rows.set("src", [entry("inner", "dir")]);
    rows.set("src/inner", [entry("leaf")]);
    const tree = new ProjectTree({ ...project, host: "saved" }, client);
    await tree.load();
    await tree.openDirectory("src/inner");
    vi.mocked(client.list).mockRejectedValueOnce(
      new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
    );
    await tree.refresh();
    if (kind === "root missing") rows.set("", []);
    if (kind === "root retyped") rows.set("", [entry("src")]);
    if (kind === "inner missing") rows.set("src", []);
    const gate = deferred<FsListingView>();
    if (kind === "collapse") vi.mocked(client.list).mockReturnValueOnce(gate.promise);
    vi.mocked(client.list).mockClear();
    const recovery = tree.relist("src/inner");
    if (kind === "collapse") {
      await vi.waitUntil(() => tree.getSnapshot().folders.get("")?.state === "loading");
      await tree.toggle("src");
      await vi.waitUntil(() => saved.get("p")?.length === 0);
    }
    const saves = vi.mocked(client.saveBranches).mock.calls.length;
    if (kind === "collapse") gate.resolve({ path: "", entries: rows.get("")! });
    expect(await recovery).toBe(false);
    expect(vi.mocked(client.list).mock.calls.map(([, path]) => path)).toEqual(
      kind === "inner missing" ? ["", "src"] : [""],
    );
    expect(client.saveBranches).toHaveBeenCalledTimes(saves);
    expect([...tree.getSnapshot().open]).toEqual(kind === "collapse" ? [] : ["src", "src/inner"]);
    expect(
      [...tree.getSnapshot().folders.values()].some((folder) => folder.state === "failed"),
    ).toBe(false);
    expect(client.status).not.toHaveBeenCalled();
  },
);

it.each(["refresh", "reconnect", "activation"])(
  "successful %s retires unvisited proof but preserves concurrent newer proof",
  async (kind) => {
    const { client, rows } = fixture();
    rows.set("", [entry("a", "dir"), entry("cold", "dir"), entry("newer", "dir")]);
    rows.set("a", [entry("open-leaf")]);
    rows.set("cold", [entry("retire-me")]);
    rows.set("newer", [entry("old-newer")]);
    const tree = new ProjectTree({ ...project, host: "saved" }, client);
    await tree.load();
    await tree.toggle("a");
    await tree.list("cold");
    await tree.list("newer");
    if (kind !== "refresh") {
      vi.mocked(client.list).mockRejectedValueOnce(
        new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
      );
      await tree.refresh();
    }
    const gate = deferred<FsListingView>();
    const original = vi.mocked(client.list).getMockImplementation()!;
    vi.mocked(client.list).mockImplementation((id, path) =>
      path === "a" ? gate.promise : original(id, path),
    );
    const pass =
      kind === "refresh" ? tree.refresh() : kind === "reconnect" ? tree.relist("") : tree.load();
    await vi.waitFor(() => expect(tree.getSnapshot().folders.get("a")?.state).toBe("loading"));
    rows.set("newer", [entry("latest-concurrent")]);
    await tree.list("newer", true);
    gate.resolve({ path: "a", entries: [entry("open-leaf")] });
    await pass;
    expect(
      flatten(
        tree.getSnapshot().folders,
        tree.getSnapshot().open,
        false,
        "retire-me",
        tree.getSnapshot().index,
      ),
    ).toEqual([]);
    vi.mocked(client.list).mockRejectedValueOnce(
      new SessionCommandError({ code: "connect_failed", message: "Disconnected again" }),
    );
    await tree.refresh();
    const state = tree.getSnapshot();
    expect(state.folders.get("cold")?.offline).not.toBe(true);
    expect(flatten(state.folders, state.open, false, "retire-me", state.index)).toEqual([]);
    expect(state.folders.get("newer")?.offline).toBe(true);
    expect(state.folders.get("newer")?.entries.map((e) => e.rawName)).toEqual([
      "latest-concurrent",
    ]);
  },
);

it("ordinary online activation retains warm collapsed filter proof", async () => {
  const { client } = nested();
  const tree = new ProjectTree({ ...project, host: "saved" }, client);
  await tree.load();
  await tree.openDirectory("deep/inner");
  await tree.toggle("deep");
  tree.deactivate();
  await tree.load();
  const online = tree.getSnapshot();
  expect(
    flatten(online.folders, online.open, false, "file", online.index).map((r) => r.path),
  ).toEqual(["deep", "deep/inner", "deep/inner/file"]);
  vi.mocked(client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await tree.refresh();
  expect(tree.getSnapshot().folders.get("deep/inner")?.offline).toBe(true);
});

it("marks the latest successfully relisted sibling offline when an older sibling request fails", async () => {
  const { client, rows } = fixture();
  rows.set("", [entry("a", "dir"), entry("b", "dir"), entry("denied", "dir")]);
  rows.set("a", [entry("cached-a")]);
  rows.set("b", [entry("old-b")]);
  rows.set("denied", [entry("revoked-secret")]);
  const tree = new ProjectTree({ ...project, host: "saved" }, client);
  await tree.load();
  await tree.toggle("a");
  await tree.toggle("b");
  await tree.toggle("denied");
  const failing = deferred<FsListingView>();
  vi.mocked(client.list).mockReturnValueOnce(failing.promise);
  const pending = tree.relist("a");
  rows.set("b", [entry("latest-b")]);
  await tree.relist("b");
  vi.mocked(client.list).mockRejectedValueOnce(new Error("Permission denied"));
  await tree.relist("denied");
  failing.reject(new SessionCommandError({ code: "connect_failed", message: "Disconnected" }));
  await pending;
  const state = tree.getSnapshot();
  expect(state.folders.get("b")?.state).toBe("stale");
  expect(state.folders.get("b")?.offline).toBe(true);
  expect(state.folders.get("b")?.entries.map((e) => e.rawName)).toEqual(["latest-b"]);
  expect(state.folders.get("a")?.entries.map((e) => e.rawName)).toEqual(["cached-a"]);
  expect(state.folders.get("denied")?.offline).not.toBe(true);
  expect(flatten(state.folders, state.open, false, "revoked", state.index)).toEqual([]);
  expect([...state.folders.values()].some((folder) => folder.state === "loading")).toBe(false);
});

it("caches pending children against their latest verified parent and excludes removed or retyped siblings", async () => {
  const { client, rows } = fixture();
  rows.set("", [
    entry("src", "dir"),
    entry("waiting", "dir"),
    entry("removed", "dir"),
    entry("retyped", "dir"),
  ]);
  rows.set("src", [entry("latest-child")]);
  rows.set("waiting", [entry("cached-waiting")]);
  rows.set("removed", [entry("revoked-removed")]);
  rows.set("retyped", [entry("revoked-retyped")]);
  const tree = new ProjectTree({ ...project, host: "saved" }, client);
  await tree.load();
  await tree.toggle("src");
  await tree.toggle("waiting");
  await tree.toggle("removed");
  await tree.toggle("retyped");
  const failing = deferred<FsListingView>();
  const superseded = deferred<FsListingView>();
  vi.mocked(client.list)
    .mockReturnValueOnce(failing.promise)
    .mockReturnValueOnce(superseded.promise);
  const child = tree.relist("src");
  const waiting = tree.relist("waiting");
  rows.set("", [
    entry("src", "dir"),
    entry("waiting", "dir"),
    entry("retyped"),
    entry("latest-root"),
  ]);
  await tree.list("", true);
  failing.reject(new SessionCommandError({ code: "connect_failed", message: "Disconnected" }));
  await child;
  superseded.resolve({ path: "waiting", entries: [entry("obsolete")] });
  await waiting;
  const state = tree.getSnapshot();
  expect(state.folders.get("")?.offline).toBe(true);
  expect(state.folders.get("")?.entries.some((e) => e.rawName === "latest-root")).toBe(true);
  expect(state.folders.get("src")?.offline).toBe(true);
  expect(state.folders.get("src")?.entries.map((e) => e.rawName)).toEqual(["latest-child"]);
  expect(state.folders.get("waiting")?.offline).toBe(true);
  expect(state.folders.get("waiting")?.entries.map((e) => e.rawName)).toEqual(["cached-waiting"]);
  expect(state.folders.get("removed")?.offline).not.toBe(true);
  expect(state.folders.get("retyped")?.offline).not.toBe(true);
  expect(flatten(state.folders, state.open, false, "revoked", state.index)).toEqual([]);
  expect([...state.folders.values()].some((folder) => folder.state === "loading")).toBe(false);
});

it("settles overlapping sibling requests on disconnect and permits reconnect before an old sibling reply", async () => {
  const { client, rows } = fixture();
  rows.set("", [entry("a", "dir"), entry("b", "dir")]);
  rows.set("a", [entry("new-a")]);
  rows.set("b", [entry("new-b")]);
  const first = deferred<FsListingView>();
  const second = deferred<FsListingView>();
  let pendingA = true;
  let pendingB = true;
  vi.mocked(client.list).mockImplementation(async (_id, path) => {
    if (path === "a" && pendingA) {
      pendingA = false;
      await first.promise;
      throw new SessionCommandError({ code: "connect_failed", message: "Disconnected" });
    }
    if (path === "b" && pendingB) {
      pendingB = false;
      return second.promise;
    }
    return { path, entries: rows.get(path) ?? [] };
  });
  const tree = new ProjectTree({ ...project, host: "saved" }, client);
  await tree.load();
  const openingA = tree.toggle("a");
  const openingB = tree.toggle("b");
  expect(tree.getSnapshot().folders.get("b")?.state).toBe("loading");
  first.resolve({ path: "a", entries: [] });
  await openingA;
  expect(tree.getSnapshot().folders.get("b")?.state).toBe("failed");
  expect(tree.getSnapshot().folders.get("b")?.offline).toBe(true);
  expect(await tree.relist("a")).toBe(true);
  expect(tree.getSnapshot().folders.get("b")?.state).toBe("failed");
  const retryB = tree.toggle("b");
  await retryB;
  expect(
    tree
      .getSnapshot()
      .folders.get("b")
      ?.entries.map((e) => e.rawName),
  ).toEqual(["new-b"]);
  second.resolve({ path: "b", entries: [entry("obsolete")] });
  await openingB;
  expect(tree.getSnapshot().folders.get("b")?.state).toBe("ready");
  expect(
    tree
      .getSnapshot()
      .folders.get("b")
      ?.entries.map((e) => e.rawName),
  ).toEqual(["new-b"]);
  expect(tree.getSnapshot().open.has("b")).toBe(true);
  expect([...tree.getSnapshot().folders.values()].some((f) => f.state === "loading")).toBe(false);
});

/** `a/current` (or `current`) is a link to a folder: its parent lists it as a link. */
function linked(start: string, host: string | null = "saved") {
  const { client, rows, saved } = fixture();
  rows.set("", [entry("a", "dir"), entry("current", "link")]);
  rows.set("a", [entry("current", "link"), entry("x.txt")]);
  rows.set(start, [entry("f.txt")]);
  const tree = new ProjectTree({ ...project, host }, client);
  tree.setStart(start);
  const shown = () => {
    const s = tree.getSnapshot();
    return flatten(s.folders, s.open, false, "", s.index, start).map((r) => r.path);
  };
  return { client, rows, saved, tree, shown };
}

describe("a start folder behind a link", () => {
  it("keeps its files through a Refresh that lists an open parent after it", async () => {
    const { tree, saved, shown } = linked("a/current", null);
    saved.set("p", ["a"]);
    await tree.load();
    await tree.list("a/current");
    expect(shown()).toEqual(["a/current/f.txt"]);
    await tree.refresh();
    expect(shown()).toEqual(["a/current/f.txt"]);
  });

  it("keeps its files when Files shows again and the host's root is listed", async () => {
    const { tree, shown } = linked("current");
    await tree.load();
    await tree.list("current");
    tree.suspend();
    await tree.load();
    expect(shown()).toEqual(["current/f.txt"]);
  });

  it("lists it on Reconnect after its listing lost the connection", async () => {
    const { tree, client, rows, shown } = linked("current");
    await tree.load();
    vi.mocked(client.list).mockRejectedValueOnce(
      new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
    );
    await tree.list("current", true);
    expect(tree.getSnapshot().folders.get("current")?.offline).toBe(true);
    rows.set("current", [entry("g.txt")]);
    expect(await tree.relist("current")).toBe(true);
    expect(shown()).toEqual(["current/g.txt"]);
  });

  it("lists it on Retry after its listing failed", async () => {
    const { tree, client, shown } = linked("current", null);
    await tree.load();
    vi.mocked(client.list).mockRejectedValueOnce(new Error("Permission denied"));
    await tree.list("current", true);
    expect(tree.getSnapshot().folders.get("current")?.state).toBe("failed");
    expect(await tree.relist("current")).toBe(true);
    expect(shown()).toEqual(["current/f.txt"]);
  });

  it("is listed by Refresh even when the project root cannot be listed", async () => {
    const { tree, client, rows, shown } = linked("current", null);
    await tree.load();
    await tree.list("current");
    rows.set("current", [entry("h.txt")]);
    vi.mocked(client.list).mockRejectedValueOnce(new Error("Permission denied"));
    await tree.refresh();
    expect(tree.getSnapshot().folders.get("")?.state).toBe("failed");
    expect(shown()).toEqual(["current/h.txt"]);
  });
});

describe("the next start folder behind a link", () => {
  it("keeps it while its parent's listing lands before the tree moves there", async () => {
    const { client, rows } = fixture();
    rows.set("", [entry("a", "dir")]);
    rows.set("a", [entry("current", "link")]);
    rows.set("a/current", [entry("f.txt")]);
    const tree = new ProjectTree(project, client);
    await tree.load();
    const held = deferred<FsListingView>();
    vi.mocked(client.list).mockImplementationOnce(() => held.promise);
    const following = tree.follow("a/current");
    // The parent answers first: it lists the folder as a link.
    await tree.list("a", true);
    expect(tree.getSnapshot().folders.get("a/current")?.state).toBe("loading");
    held.resolve({ path: "a/current", entries: [entry("f.txt")] });
    expect(await following).toBe(true);
    await tree.list("a", true);
    tree.setStart("a/current");
    const s = tree.getSnapshot();
    expect(flatten(s.folders, s.open, false, "", s.index, "a/current").map((r) => r.path)).toEqual([
      "a/current/f.txt",
    ]);
  });
});

it("lists the shell's folder after a Refresh and Collapse all while it was listing", async () => {
  const { client } = fixture();
  const tree = new ProjectTree(project, client);
  await tree.load();
  const plain = vi.mocked(client.list).getMockImplementation()!;
  const held = deferred<FsListingView>();
  vi.mocked(client.list).mockImplementationOnce(() => held.promise);
  // The shell runs `cd src` on a slow host.
  const first = tree.follow("src");
  // Refresh leaves the folder stale, so the Inspector follows it again.
  await tree.refresh();
  expect(tree.getSnapshot().folders.get("src")?.state).toBe("stale");
  const again = tree.follow("src");
  // Collapse all before the first listing answers.
  tree.collapse();
  held.resolve(await plain("p", "src"));
  await first;
  expect(await again).toBe(true);
  expect(tree.getSnapshot().folders.get("src")?.state).toBe("ready");
});

it("lists a linked start on Reconnect through its parent", async () => {
  const { tree, client, saved } = linked("a/current");
  saved.set("p", ["a"]);
  await tree.load();
  await tree.list("a/current");
  vi.mocked(client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await tree.list("a", true);
  expect(tree.getSnapshot().folders.get("a/current")?.offline).toBe(true);
  expect(await tree.relist("a")).toBe(true);
  expect(tree.getSnapshot().folders.get("a/current")?.state).toBe("ready");
  expect(tree.getSnapshot().folders.get("a/current")?.offline).toBeFalsy();
});

it("keeps open folders below the start through a Refresh whose project root fails", async () => {
  const { tree, client, rows, shown } = linked("current", null);
  rows.set("current", [entry("sub", "dir"), entry("f.txt")]);
  rows.set("current/sub", [entry("deep.txt")]);
  await tree.load();
  await tree.list("current");
  await tree.toggle("current/sub");
  expect(shown()).toEqual(["current/sub", "current/sub/deep.txt", "current/f.txt"]);
  vi.mocked(client.list).mockRejectedValueOnce(new Error("Permission denied"));
  await tree.refresh();
  expect(shown()).toEqual(["current/sub", "current/sub/deep.txt", "current/f.txt"]);
});

it("starts at the project root for a start that is not a plain relative path", () => {
  const tree = new ProjectTree(project, fixture().client);
  for (const bad of ["./x", "x/./y", "x//y", "../x", "/x", "x\\y"]) {
    expect(() => tree.setStart(bad)).not.toThrow();
    expect(tree.start).toBe("");
  }
  tree.setStart("src");
  expect(tree.start).toBe("src");
});

/** `src` followed on a saved host whose project root dropped the connection. */
async function dropped() {
  const { client, rows, saved } = fixture();
  const tree = new ProjectTree({ ...project, host: "saved" }, client);
  tree.setStart("src");
  await tree.load();
  expect(tree.getSnapshot().folders.get("src")?.state).toBe("ready");
  vi.mocked(client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await tree.refresh();
  expect(tree.getSnapshot().folders.get("src")?.offline).toBe(true);
  rows.set("src", [entry("back.txt")]);
  return { client, rows, saved, tree };
}
const src = (tree: ProjectTree) => tree.getSnapshot().folders.get("src");

describe("a followed folder after its host drops", () => {
  it("lists it when Files shows again once the host is back", async () => {
    const { tree } = await dropped();
    tree.suspend();
    await tree.load();
    expect(src(tree)?.state).toBe("ready");
    expect(src(tree)?.offline).toBeFalsy();
    expect(src(tree)?.entries.map((e) => e.rawName)).toEqual(["back.txt"]);
  });

  it("lists it when Files shows again even if the project root cannot be listed", async () => {
    const { tree, client } = await dropped();
    vi.mocked(client.list).mockRejectedValueOnce(new Error("Permission denied"));
    tree.suspend();
    await tree.load();
    expect(tree.getSnapshot().folders.get("")?.state).toBe("failed");
    expect(src(tree)?.state).toBe("ready");
    expect(src(tree)?.offline).toBeFalsy();
  });

  it("lists it on Reconnect even if the project root cannot be listed", async () => {
    const { tree, client } = await dropped();
    vi.mocked(client.list).mockRejectedValueOnce(new Error("Permission denied"));
    expect(await tree.relist("src")).toBe(true);
    expect(tree.getSnapshot().folders.get("")?.state).toBe("failed");
    expect(src(tree)?.state).toBe("ready");
    expect(src(tree)?.offline).toBeFalsy();
  });
});

it("keeps Expand all in a followed folder across a restart and a Reconnect", async () => {
  const { client, rows, saved } = fixture();
  rows.set("src", [entry("lib", "dir"), entry("a")]);
  rows.set("src/lib", [entry("deep", "dir"), entry("l.txt")]);
  rows.set("src/lib/deep", [entry("d.txt")]);
  const tree = new ProjectTree({ ...project, host: "saved" }, client);
  tree.setStart("src");
  await tree.load();
  await tree.expandAll(false);
  await vi.waitFor(() =>
    expect(saved.get("p")).toEqual(expect.arrayContaining(["src", "src/lib", "src/lib/deep"])),
  );
  // A new tree built from the saved paths keeps them open.
  const next = new ProjectTree({ ...project, host: "saved" }, client);
  next.setStart("src");
  await next.load();
  expect(next.getSnapshot().open).toEqual(new Set(["src", "src/lib", "src/lib/deep"]));
  expect(next.getSnapshot().folders.get("src/lib/deep")?.state).toBe("ready");
  // Reconnect lists them again.
  vi.mocked(client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await next.refresh();
  expect(next.getSnapshot().folders.get("src/lib/deep")?.offline).toBe(true);
  expect(await next.relist("src")).toBe(true);
  expect(next.getSnapshot().folders.get("src/lib/deep")?.state).toBe("ready");
  expect(next.getSnapshot().folders.get("src/lib/deep")?.offline).toBeFalsy();
});

it("keeps a linked parent of the followed folder saved through a Refresh", async () => {
  const { client, rows, saved } = fixture();
  rows.set("", [entry("link", "link")]);
  rows.set("link/sub", [entry("lib", "dir"), entry("a")]);
  rows.set("link/sub/lib", [entry("l.txt")]);
  const tree = new ProjectTree(project, client);
  tree.setStart("link/sub");
  await tree.load();
  await tree.expandAll(false);
  await vi.waitFor(() =>
    expect(saved.get("p")).toEqual(expect.arrayContaining(["link", "link/sub", "link/sub/lib"])),
  );
  await tree.refresh();
  expect(tree.getSnapshot().open).toEqual(new Set(["link", "link/sub", "link/sub/lib"]));
  // Closing a folder saves the rest, the link included, so a restart keeps them.
  await tree.toggle("link/sub/lib");
  await vi.waitFor(() => expect(saved.get("p")).toEqual(["link", "link/sub"]));
});

it("lists a real parent of the followed folder and its open folders on Refresh", async () => {
  const { client, rows, saved } = fixture();
  rows.set("", [entry("a", "dir")]);
  rows.set("a", [entry("b", "dir"), entry("c", "dir")]);
  rows.set("a/b", [entry("f.txt")]);
  rows.set("a/c", [entry("g.txt")]);
  saved.set("p", ["a", "a/c"]);
  const tree = new ProjectTree(project, client);
  tree.setStart("a/b");
  await tree.load();
  expect(tree.getSnapshot().folders.get("a/c")?.state).toBe("ready");
  vi.mocked(client.list).mockClear();
  await tree.refresh();
  const listed = vi.mocked(client.list).mock.calls.map(([, path]) => path);
  expect(listed).toEqual(expect.arrayContaining(["", "a/b", "a", "a/c"]));
  expect(tree.getSnapshot().open).toEqual(new Set(["a", "a/c"]));
  expect(tree.getSnapshot().folders.get("a")?.state).toBe("ready");
});

it("reveals below a followed folder whose parent cannot be listed", async () => {
  const { client, rows } = fixture();
  rows.set("", [entry("a", "dir")]);
  rows.set("a/b", [entry("c", "dir")]);
  rows.set("a/b/c", [entry("f.txt")]);
  const list = vi.mocked(client.list);
  const plain = list.getMockImplementation()!;
  list.mockImplementation(async (id, path) => {
    if (path === "a") throw new Error("Permission denied");
    return plain(id, path);
  });
  const tree = new ProjectTree(project, client);
  tree.setStart("a/b");
  await tree.load();
  await tree.follow("a/b");
  expect(await tree.reveal("a/b/c/f.txt")).toBe(true);
  expect(tree.getSnapshot().open.has("a/b/c")).toBe(true);
  const s = tree.getSnapshot();
  expect(flatten(s.folders, s.open, false, "", s.index, "a/b").map((r) => r.path)).toEqual([
    "a/b/c",
    "a/b/c/f.txt",
  ]);
});

it("asks once for a saved followed folder whose listing fails when Files shows", async () => {
  const { client, saved } = fixture();
  saved.set("p", ["src"]);
  const list = vi.mocked(client.list);
  const plain = list.getMockImplementation()!;
  list.mockImplementation(async (id, path) => {
    if (path === "src") throw new Error("Permission denied");
    return plain(id, path);
  });
  const tree = new ProjectTree(project, client);
  tree.setStart("src");
  await tree.load();
  expect(tree.getSnapshot().folders.get("src")?.state).toBe("failed");
  expect(list.mock.calls.filter(([, path]) => path === "src")).toHaveLength(1);
});

it("does not open a followed folder's parents past the saved limits on Expand all", async () => {
  const { client, rows, saved } = fixture();
  vi.mocked(client.branches).mockResolvedValue({ ...branches(), maxCount: 1 });
  rows.set("", [entry("a", "dir")]);
  rows.set("a/b", [entry("f.txt")]);
  const tree = new ProjectTree(project, client);
  tree.setStart("a/b");
  await tree.load();
  await tree.expandAll(false);
  expect(tree.getSnapshot().open.size).toBe(0);
  expect(saved.get("p")).toBeUndefined();
});

const readyFolder: Folder = { entries: [entry("f.txt")], state: "ready" };
const offlineFolder = (error = "Connection reset."): Folder => ({
  entries: [],
  state: "failed",
  offline: true,
  error,
});
const deniedFolder: Folder = { entries: [], state: "failed", error: "Permission denied" };
const cardsFor = (folders: Record<string, Folder>, base: string, shown: string[] = []) =>
  folderCards(new Map(Object.entries(folders)), base, shown).map(([path, folder]) => [
    path,
    folder.offline ? "Reconnect" : "Retry",
    folder.error,
  ]);

describe("the error cards above the tree", () => {
  it("gives the folder shown Reconnect when a folder off screen failed offline", () => {
    expect(
      cardsFor(
        { "": readyFolder, src: { ...readyFolder, state: "stale" }, docs: offlineFolder() },
        "src",
      ),
    ).toEqual([["src", "Reconnect", "Connection reset."]]);
  });

  it("takes the project root's cause before another folder's", () => {
    expect(
      cardsFor(
        // `docs` comes first, as a folder that failed earlier would.
        { docs: offlineFolder("Docs reset."), "": offlineFolder("Root reset."), src: deniedFolder },
        "src",
      ),
    ).toEqual([["src", "Reconnect", "Root reset."]]);
  });

  it("offers no Reconnect while the folder shown is listed or listing", () => {
    expect(cardsFor({ docs: offlineFolder(), src: readyFolder }, "src")).toEqual([]);
    expect(
      cardsFor({ docs: offlineFolder(), src: { ...readyFolder, state: "loading" } }, "src"),
    ).toEqual([]);
  });

  it("adds nothing when a card on screen already offers Reconnect", () => {
    expect(
      cardsFor(
        {
          "": offlineFolder(),
          src: { ...readyFolder, state: "stale" },
          "src/deep": offlineFolder(),
        },
        "src",
        ["src/deep"],
      ),
    ).toEqual([["src/deep", "Reconnect", "Connection reset."]]);
  });

  it("offers Reconnect once when several folders failed offline", () => {
    expect(
      cardsFor(
        {
          "": readyFolder,
          src: readyFolder,
          "src/a": offlineFolder("A reset."),
          "src/b": offlineFolder("B reset."),
          "src/c": deniedFolder,
        },
        "src",
        ["src/a", "src/b", "src/c"],
      ),
    ).toEqual([
      ["src/a", "Reconnect", "A reset."],
      ["src/c", "Retry", "Permission denied"],
    ]);
    // The folder shown keeps its Retry card ahead of the one Reconnect.
    expect(
      cardsFor(
        {
          "": offlineFolder("Root reset."),
          src: deniedFolder,
          "src/a": offlineFolder(),
          "src/b": offlineFolder("B reset."),
        },
        "src",
        ["src/a", "src/b"],
      ),
    ).toEqual([
      ["src", "Retry", "Permission denied"],
      ["src/a", "Reconnect", "Connection reset."],
    ]);
  });

  it("shows one Reconnect after two folders fail with the host down", async () => {
    const { client, rows } = fixture();
    rows.set("src", [entry("a", "dir"), entry("b", "dir")]);
    const tree = new ProjectTree({ ...project, host: "saved" }, client);
    tree.setStart("src");
    await tree.load();
    vi.mocked(client.list).mockRejectedValue(
      new SessionCommandError({ code: "connect_failed", message: "Connection reset." }),
    );
    await tree.toggle("src/a");
    await tree.toggle("src/b");
    const s = tree.getSnapshot();
    const shown = flatten(s.folders, s.open, false, "", s.index, "src").map((r) => r.path);
    expect(
      folderCards(s.folders, "src", shown).filter(([, folder]) => folder.offline),
    ).toHaveLength(1);
  });

  it("keeps Retry when nothing failed offline", () => {
    expect(cardsFor({ "": readyFolder, src: deniedFolder }, "src")).toEqual([
      ["src", "Retry", "Permission denied"],
    ]);
  });
});

it("turns an old connection failure into Retry once another listing answers", async () => {
  const { client, rows } = fixture();
  rows.set("", [entry("lib", "dir"), entry("src", "dir")]);
  rows.set("src", [entry("a")]);
  const tree = new ProjectTree({ ...project, host: "saved" }, client);
  await tree.load();
  vi.mocked(client.list).mockRejectedValueOnce(
    new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
  );
  await tree.list("lib", true);
  expect(tree.getSnapshot().folders.get("lib")?.offline).toBe(true);
  expect(await tree.list("src", true)).toBe(true);
  expect(tree.getSnapshot().folders.get("lib")).toMatchObject({ state: "failed", offline: false });
});

const dropOnce = (client: InspectorClient) =>
  vi
    .mocked(client.list)
    .mockRejectedValueOnce(
      new SessionCommandError({ code: "connect_failed", message: "Disconnected" }),
    );
const treeRows = (tree: ProjectTree) => {
  const s = tree.getSnapshot();
  return flatten(s.folders, s.open, false, "", s.index, tree.start).map((r) => r.path);
};
const treeCards = (tree: ProjectTree) =>
  folderCards(tree.getSnapshot().folders, tree.start, treeRows(tree)).map(([path, folder]) => [
    path,
    folder.offline ? "Reconnect" : "Retry",
  ]);
function remoteTree() {
  const f = fixture();
  f.rows.set("", [entry("b", "dir"), entry("lib", "dir"), entry("src", "dir"), entry("README")]);
  f.rows.set("lib", [entry("l.txt")]);
  f.rows.set("src", [entry("a", "dir"), entry("c", "dir"), entry("s.txt")]);
  f.rows.set("src/c", [entry("c.txt")]);
  return { ...f, tree: new ProjectTree({ ...project, host: "saved" }, f.client) };
}

/** The project root failed offline with its rows on screen, then `lib` lists. */
async function rootDropped() {
  const f = remoteTree();
  await f.tree.load();
  dropOnce(f.client);
  await f.tree.refresh();
  expect(f.tree.getSnapshot().folders.get("")).toMatchObject({ state: "failed", offline: true });
  await f.tree.toggle("lib");
  return f;
}

describe("a listing that answers after an outage", () => {
  const withLib = ["b", "lib", "lib/l.txt", "src", "README"];

  it("keeps the root's rows and one Reconnect, which lists the root and removes the card", async () => {
    const { tree, rows } = await rootDropped();
    expect(treeRows(tree)).toEqual(withLib);
    expect(treeCards(tree)).toEqual([["", "Reconnect"]]);
    const [card] = folderCards(tree.getSnapshot().folders, "", treeRows(tree));
    expect(card?.[1].error).toBe("Disconnected");
    rows.get("")!.push(entry("new.txt"));
    expect(await tree.relist("")).toBe(true);
    expect(treeRows(tree)).toEqual([...withLib.slice(0, -1), "new.txt", "README"]);
    expect(treeCards(tree)).toEqual([]);
  });

  it("offers Retry, not Reconnect, for a followed folder that is then denied", async () => {
    const { tree, client } = await rootDropped();
    vi.mocked(client.list).mockRejectedValueOnce(new Error("Permission denied"));
    await tree.follow("b");
    tree.setStart("b");
    expect(treeCards(tree)).toEqual([["b", "Retry"]]);
  });

  it("offers Reconnect for a stale start folder, then expands and reads Git again", async () => {
    const { tree, client } = remoteTree();
    tree.setStart("src");
    await tree.load();
    dropOnce(client);
    await tree.refresh();
    expect(tree.getSnapshot().folders.get("src")).toMatchObject({ state: "stale", offline: true });
    await tree.toggle("src/c");
    expect(treeRows(tree)).toEqual(["src/a", "src/c", "src/c/c.txt", "src/s.txt"]);
    expect(treeCards(tree)).toEqual([["src", "Reconnect"]]);
    expect(await tree.relist("src")).toBe(true);
    expect(treeCards(tree)).toEqual([]);
    await tree.expandAll(false);
    expect(tree.getSnapshot().open.has("src/a")).toBe(true);
    await tree.git();
    expect(tree.getSnapshot().git).toBe("ready");
  });

  it("gives the start folder Reconnect and a never-listed folder below it Retry", async () => {
    const { tree, client } = remoteTree();
    tree.setStart("src");
    await tree.load();
    dropOnce(client);
    await tree.toggle("src/a");
    await tree.toggle("src/c");
    expect(treeCards(tree)).toEqual([
      ["src", "Reconnect"],
      ["src/a", "Retry"],
    ]);
  });

  it("keeps the rows of a failed folder below a stale root", async () => {
    const { tree, client, rows } = remoteTree();
    rows.set("src/new", [entry("n.txt")]);
    await tree.load();
    await tree.toggle("src");
    dropOnce(client);
    await tree.list("src", true);
    expect(tree.getSnapshot().folders.get("")).toMatchObject({ state: "stale", offline: true });
    expect(tree.getSnapshot().folders.get("src")).toMatchObject({ state: "failed", offline: true });
    const before = treeRows(tree);
    expect(before).toContain("src/s.txt");
    expect(await tree.list("src/new")).toBe(true);
    expect(treeRows(tree)).toEqual(before);
    expect(treeCards(tree)).toEqual([["", "Reconnect"]]);
  });
});

it("lists the shell's next folder when Files shows again after a Refresh and a tab switch", async () => {
  const { client } = fixture();
  const tree = new ProjectTree({ ...project, host: "saved" }, client);
  await tree.load();
  const slow = deferred<FsListingView>();
  vi.mocked(client.list).mockReturnValueOnce(slow.promise);
  const first = tree.follow("src");
  await tree.refresh();
  const again = tree.follow("src");
  tree.suspend();
  slow.resolve({ path: "src", entries: [] });
  expect(await first).toBe(false);
  expect(await again).toBe(false);
  expect(src(tree)?.state).toBe("stale");
  await tree.load();
  expect(src(tree)?.state).toBe("ready");
  expect(src(tree)?.entries.map((e) => e.rawName)).toEqual(["a", "b", "c"]);
});
