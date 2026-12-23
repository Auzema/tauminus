// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, test, vi } from "vitest";

import { FOLDER_READ_ONLY, type InspectorClient, readOnlyFolder } from "./inspector.ts";

const scope = { host: null, root: "/elsewhere", context: "" };

describe("readOnlyFolder", () => {
  const browse = {
    list: vi.fn<InspectorClient["list"]>(async (_p, path) => ({ path, entries: [] })),
    read: vi.fn<InspectorClient["read"]>(),
    readRange: vi.fn<InspectorClient["readRange"]>(),
    linkTarget: vi.fn<InspectorClient["linkTarget"]>(async () => ({
      path: "lib",
      directory: true,
    })),
  };
  const folder = readOnlyFolder({ context: async () => "ctx" }, browse);

  test("lists and reads through the folder view", async () => {
    await folder.list("p", "src");
    expect(browse.list).toHaveBeenCalledWith("p", "src");
    expect(await folder.context("p")).toBe("ctx");
  });

  test("opens links through the folder view, which keeps them inside the folder", async () => {
    expect(await folder.linkTarget("p", "alias")).toEqual({ path: "lib", directory: true });
    expect(browse.linkTarget).toHaveBeenCalledWith("p", "alias");
    browse.linkTarget.mockRejectedValueOnce(new Error("path escapes the project root"));
    await expect(folder.linkTarget("p", "away")).rejects.toThrow("escapes");
  });

  test("refuses everything that writes, runs Git or reveals on the desktop", async () => {
    const refused = [
      folder.mutate("p", scope, { kind: "create", path: "a", entry: "file" }),
      folder.write("p", scope, "a", "x", {
        encoding: null,
        bom: false,
        lineEnding: null,
        auto: false,
        expected: null,
      }),
      folder.diff("p", "a", false),
      folder.reveal("p", "a"),
    ];
    await Promise.all(refused.map((call) => expect(call).rejects.toThrow(FOLDER_READ_ONLY)));
    await expect(folder.status("p")).rejects.toThrow("Git is shown for projects only.");
    expect("scanPorts" in folder && folder.scanPorts !== undefined).toBe(false);
    expect("download" in folder && folder.download !== undefined).toBe(false);
  });

  test("saves no open folders", async () => {
    await folder.saveBranches("p", ["src"], "/elsewhere", "");
    expect((await folder.branches("p", "/elsewhere", "")).paths).toEqual([]);
  });
});
