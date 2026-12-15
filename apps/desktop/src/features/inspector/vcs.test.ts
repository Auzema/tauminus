// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import { expect, it } from "vitest";
import { gitRoot } from "./git-root.ts";
import { folderStatuses, ignoreQuery, isIgnored, projectPrefix, vcsOf } from "./vcs.ts";

it("reads one state from a porcelain code", () => {
  expect(vcsOf(" M")).toBe("modified");
  expect(vcsOf("MM")).toBe("modified");
  expect(vcsOf("??")).toBe("unversioned");
  expect(vcsOf("UU")).toBe("conflicted");
  expect(vcsOf("AA")).toBe("conflicted");
  expect(vcsOf("A ")).toBe("added");
  expect(vcsOf(" D")).toBe("deleted");
  expect(vcsOf("R ")).toBe("renamed");
  expect(vcsOf("M")).toBe("modified");
});

it("colours a folder unversioned only when everything below is untracked", () => {
  const s = folderStatuses([
    { path: "new/a.txt", status: "??" },
    { path: "src/x/b.ts", status: "??" },
    { path: "src/c.ts", status: " M" },
  ]);
  expect(s.get("new")).toBe("unversioned");
  expect(s.get("src")).toBe("modified");
  expect(s.get("src/x")).toBe("unversioned");
  expect(s.get("")).toBe("modified");
  expect(s.has("src/c.ts")).toBe(false);
});

it("places a project inside its repository", () => {
  expect(projectPrefix("/r", "/r")).toBe("");
  expect(projectPrefix("/r/apps/web", "/r")).toBe("apps/web/");
  expect(projectPrefix("/rx", "/r")).toBeUndefined();
  expect(projectPrefix("/elsewhere", "/r")).toBeUndefined();
});

it("places a Windows project inside its repository whatever its letter case", () => {
  expect(projectPrefix(gitRoot("D:\\tamius\\repo"), gitRoot("D:/Tamius/repo"))).toBe("");
  expect(projectPrefix(gitRoot("D:\\tamius\\repo\\web"), gitRoot("D:/Tamius/repo"))).toBe("web/");
  expect(projectPrefix("/R/web", "/r")).toBeUndefined();
});

it("dims a path when it or a folder above it is ignored", () => {
  const ignored = new Set(["node_modules", "src/gen"]);
  expect(isIgnored(ignored, "node_modules")).toBe(true);
  expect(isIgnored(ignored, "node_modules/react/index.js")).toBe(true);
  expect(isIgnored(ignored, "src/gen/a.ts")).toBe(true);
  expect(isIgnored(ignored, "src/generated")).toBe(false);
  expect(isIgnored(ignored, "src")).toBe(false);
  expect(isIgnored(new Set(), "node_modules")).toBe(false);
});

it("asks about one folder's entries as repository paths, never below an ignored folder", () => {
  const ignored = new Set(["dist"]);
  expect(ignoreQuery("apps/web/", "", ["src", "dist"], ignored)).toEqual([
    "apps/web/src",
    "apps/web/dist",
  ]);
  expect(ignoreQuery("", "src", ["a.ts"], ignored)).toEqual(["src/a.ts"]);
  expect(ignoreQuery("", "dist/assets", ["x.js"], ignored)).toEqual([]);
  expect(
    ignoreQuery(
      "",
      "",
      Array.from({ length: 2_500 }, (_, i) => `f${i}`),
      ignored,
    ),
  ).toHaveLength(2_000);
});
