// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { directoryReport, pathQuery, pathSuggestions } from "./path-suggestions.ts";
import { tokenize } from "./tokenize.ts";

const query = (line: string, cwd = "/work/src", root = "/work") =>
  pathQuery(line, tokenize(line), cwd, root);
const entry = (rawName: string, kind = "file") => ({ rawName, kind });

describe("path completion", () => {
  it("uses the marked directory and lists one project-relative folder", () => {
    expect(query("cat ./lib/na")).toEqual({ folder: "src/lib", prefix: "na", base: "./lib/" });
    expect(query("cat /work/src/na")).toEqual({ folder: "src", prefix: "na", base: "/work/src/" });
    expect(query("cat fi", "C:/Work/src", "C:\\Work")).toEqual({
      folder: "src",
      prefix: "fi",
      base: "",
    });
    expect(query("cat /elsewhere/se")).toBeUndefined();
    expect(query("cat na", "/workbench")).toBeUndefined();
  });

  it.each([
    "cat ../na",
    "cat $HOME/na",
    "cat 'na",
    "cat --na",
    "na",
    "cat a\\ b",
    "cat `echo na",
    "cat foo; cat na",
  ])("skips an ambiguous word or context in %s", (line) => {
    expect(query(line)).toBeUndefined();
  });

  it("accepts a bounded OSC 7 file URI without interpreting shell syntax", () => {
    expect(directoryReport("file://web/work/our%20files")).toEqual({
      authority: "web",
      path: "/work/our files",
    });
    expect(directoryReport("file:///C:/Work")).toEqual({ authority: "", path: "C:/Work" });
    for (const report of [
      "https://web/work",
      "file://user@web/work",
      "file:///work/%0A",
      "file:///work/%2Felse",
      "file:///work/../other",
      "file:///" + "x".repeat(5000),
    ])
      expect(directoryReport(report)).toBeUndefined();
  });

  it("only offers literal words and directories, bounded by the shared menu limit", () => {
    const q = query("cat ./n")!;

    const entries = [
      entry("nested", "dir"),
      entry("n space"),
      entry("n\nwhoami"),
      entry("n$(cmd)"),
      entry("no-link", "link"),
      ...Array.from({ length: 90 }, (_, i) => entry("n" + String(i))),
    ];
    const items = pathSuggestions(q, entries, 3);
    expect(items.map((s) => s.name)).toEqual(["./nested/", "./n0", "./n1"]);
  });
});
