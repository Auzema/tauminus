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

  it("maps host-family roots and shell-literal punctuation to the actual directory", () => {
    expect(query("cat lib++/lib", "/srv/a/b/src", "/srv/a\\b")).toBeUndefined();
    expect(query("cat lib++/lib", "/srv/a\\b/src", "/srv/a\\b")).toEqual({
      folder: "src/lib++",
      prefix: "lib",
      base: "lib++/",
    });
    expect(query("cat n", "/c:/WORK/src", "C:\\Work")?.folder).toBe("src");
    expect(query("cat n", "/C:/K/src", "c:\\?")).toBeUndefined();
    expect(query("cat n", "/srv/app", "/srv/App")).toBeUndefined();
    const q = query("cat lib++/lib")!;
    expect(
      pathSuggestions(q, [entry("libstdc++.so"), entry("lib*.so"), entry("lib$(pwd)")], 50).map(
        (item) => item.name,
      ),
    ).toEqual(["lib++/libstdc++.so"]);
  });

  it("keeps a literal equals inside arguments and leaves shell expansion to the shell", () => {
    const first = query("cat year")!;
    expect(pathSuggestions(first, [entry("year=2026", "dir")], 1)[0]?.name).toBe("year=2026/");
    expect(query("cat year=2026/pa")?.folder).toBe("src/year=2026");
    expect(query("cat =cmd")).toBeUndefined();
    expect(query("X=7 y")).toBeUndefined();
    expect(pathSuggestions(query("cat ")!, [entry("=cmd")], 1)).toEqual([]);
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
    expect(directoryReport("file:///C:/Work")).toEqual({ authority: "", path: "/C:/Work" });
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
