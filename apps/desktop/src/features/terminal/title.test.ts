// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { sanitizeTitle } from "./title.ts";

describe("sanitizeTitle", () => {
  it("names a Windows console after its program, not its path", () => {
    expect(sanitizeTitle("C:\\WINDOWS\\system32\\cmd.exe")).toBe("cmd");
    expect(sanitizeTitle("C:\\Program Files\\PowerShell\\7\\pwsh.exe")).toBe("pwsh");
    expect(sanitizeTitle("C:/Windows/System32/WindowsPowerShell/v1.0/powershell.EXE")).toBe(
      "powershell",
    );
  });

  it("keeps a title a program set itself", () => {
    expect(sanitizeTitle("vim README.md")).toBe("vim README.md");
    expect(sanitizeTitle("user@box: ~/src")).toBe("user@box: ~/src");
    expect(sanitizeTitle("Administrator: C:\\WINDOWS\\system32\\cmd.exe")).toBe(
      "Administrator: C:\\WINDOWS\\system32\\cmd.exe",
    );
    expect(sanitizeTitle("/usr/bin/top")).toBe("/usr/bin/top");
  });

  it("drops control characters and keeps 120 characters at most", () => {
    expect(sanitizeTitle(" a\u0007b\u009bc ")).toBe("abc");
    expect(sanitizeTitle("x".repeat(200))).toHaveLength(120);
  });
});
