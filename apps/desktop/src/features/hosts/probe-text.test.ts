// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { factText } from "./probe-text.ts";

describe("factText", () => {
  it("puts the program's name before a bare version", () => {
    expect(factText({ name: "bash", version: "5.2.15" })).toBe("bash 5.2.15");
  });

  it("keeps a version that already names the program", () => {
    expect(factText({ name: "zsh", version: "zsh 5.9" })).toBe("zsh 5.9");
    expect(factText({ name: "Zsh", version: "zsh 5.9" })).toBe("zsh 5.9");
  });

  it("drops .exe from a Windows program's name", () => {
    expect(factText({ name: "powershell.exe", version: "5.1.26100" })).toBe("powershell 5.1.26100");
  });

  it("shows the name alone when no version is known", () => {
    expect(factText({ name: "nu", version: null })).toBe("nu");
    expect(factText({ name: "nu", version: "" })).toBe("nu");
  });
});
