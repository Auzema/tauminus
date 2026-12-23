// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";
import { belowRoot, belowRoots } from "./git-root.ts";

it("reads a path below a root, the root itself as empty", () => {
  expect(belowRoot("/repo", "/repo")).toBe("");
  expect(belowRoot("/repo/src/a.ts", "/repo")).toBe("src/a.ts");
  expect(belowRoot("/repox/a.ts", "/repo")).toBeUndefined();
  expect(belowRoot("/other", "/repo")).toBeUndefined();
});

it("keeps letter case on a POSIX root", () => {
  expect(belowRoot("/Repo/a.ts", "/repo")).toBeUndefined();
});

it("ignores letter case on a Windows root, as the host does", () => {
  expect(belowRoot("D:/tamius/repo", "D:/Tamius/repo")).toBe("");
  expect(belowRoot("D:/Tamius/repo/Web/a.ts", "d:/TAMIUS/repo")).toBe("Web/a.ts");
  expect(belowRoot("C:/Dữ liệu/a.ts", "C:/DỮ LIỆU")).toBe("a.ts");
  expect(belowRoot("//Server/Share/a.ts", "//server/share")).toBe("a.ts");
  expect(belowRoot("C:/src/a.ts", "C:")).toBe("src/a.ts");
  expect(belowRoot("c:/src/a.ts", "C:")).toBe("src/a.ts");
  expect(belowRoot("D:/tamius/repox", "D:/Tamius/repo")).toBeUndefined();
});

it("keeps apart names NTFS keeps apart", () => {
  expect(belowRoot("D:/\u212Aey/a.ts", "D:/key")).toBeUndefined();
});

it("reads a path below the first root it is inside, a linked root's physical path too", () => {
  const roots = ["/work", "/data/work"];
  expect(belowRoots("/work/src", roots)).toBe("src");
  expect(belowRoots("/data/work", roots)).toBe("");
  expect(belowRoots("/data/work/src/deep", roots)).toBe("src/deep");
  expect(belowRoots("/data/other", roots)).toBeUndefined();
  expect(belowRoots("D:\\Data\\Work\\src", ["C:\\work", "d:\\data\\work\\"])).toBe("src");
});
