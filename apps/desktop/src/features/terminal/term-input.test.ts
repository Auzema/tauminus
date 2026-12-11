// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import {
  browse,
  continues,
  highlightShell,
  inputRows,
  lineCount,
  normalizePaste,
  onFirstLine,
  onLastLine,
  placeOf,
  remember,
  runTime,
} from "./term-input.ts";

describe("the command input's rules", () => {
  it("grows one row per line up to a cap", () => {
    expect(inputRows("")).toBe(1);
    expect(inputRows("a\nb\nc")).toBe(3);
    expect(inputRows("x\n".repeat(40))).toBe(12);
  });

  it("browses history only from the first or the last line", () => {
    const value = "one\ntwo\nthree";
    expect(onFirstLine(value, 2)).toBe(true);
    expect(onFirstLine(value, 5)).toBe(false);
    expect(onLastLine(value, value.length)).toBe(true);
    expect(onLastLine(value, 5)).toBe(false);
  });

  it("continues after a trailing backslash at the end only", () => {
    expect(continues("make \\", 6)).toBe(true);
    expect(continues("make \\  ", 8)).toBe(true);
    expect(continues("make \\", 3)).toBe(false);
    expect(continues("make", 4)).toBe(false);
  });

  it("keeps pasted lines and tabs, with LF endings", () => {
    expect(normalizePaste("a\r\nb\rc\td")).toBe("a\nb\nc\td");
    expect(lineCount("a\nb")).toBe(2);
  });

  it("colours commands, keywords, strings, variables, flags and comments", () => {
    const source = 'for f in *.log; do grep -c "x" $f | wc -l; done # count';
    const tokens = highlightShell(source);
    expect(tokens.map((t) => t.text).join("")).toBe(source);
    const kind = (text: string) => tokens.find((t) => t.text === text)?.kind;
    expect(kind("for")).toBe("kw");
    expect(kind("grep")).toBe("cmd");
    expect(kind("wc")).toBe("cmd");
    expect(kind('"x"')).toBe("str");
    expect(kind("$f")).toBe("var");
    expect(kind("-c")).toBe("flag");
    expect(kind("# count")).toBe("com");
    expect(highlightShell("FOO=1 make")[0]).toEqual({ text: "FOO=1 " });
  });

  it("shows run times as the reference does", () => {
    expect(runTime(70)).toBe("0.07s");
    expect(runTime(1400)).toBe("1.4s");
    expect(runTime(125_000)).toBe("2m 05s");
  });

  it("names a folder under home with ~", () => {
    expect(placeOf("/home/me/src", "/home/me")).toBe("~/src");
    expect(placeOf("/srv", "/home/me")).toBe("/srv");
    expect(placeOf(undefined)).toBe("");
    expect(placeOf("/C:/work/app")).toBe("C:\\work\\app");
  });

  it("remembers each command once, newest last, and browses by prefix", () => {
    let history = remember([], "git status");
    history = remember(history, "ls");
    history = remember(history, "git status");
    history = remember(history, "   ");
    expect(history).toEqual(["ls", "git status"]);
    expect(browse(history, "", 2, -1)).toEqual({ at: 1, command: "git status" });
    expect(browse(history, "l", 2, -1)).toEqual({ at: 0, command: "ls" });
    expect(browse(history, "l", 0, -1)).toBeUndefined();
    expect(browse(history, "l", 0, 1)).toEqual({ at: 2, command: "l" });
  });
});
