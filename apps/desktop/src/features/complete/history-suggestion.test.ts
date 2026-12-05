// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";
import { historySuffix, suggestibleShell, suggestionWord } from "./history-suggestion.ts";
it("accepts only bash and sh, and matches newest history before snippets", () => {
  for (const shell of ["zsh", "fish", "pwsh", "powershell.exe", "/bin/dash", undefined])
    expect(suggestibleShell(shell)).toBe(false);
  expect(suggestibleShell("/bin/bash")).toBe(true);
  expect(suggestibleShell("/bin/sh")).toBe(true);
  expect(historySuffix("git", ["git\nunsafe", "git show", "git status"], ["git add"])).toBe(
    " show",
  );
  expect(historySuffix("git", [], ["git add"])).toBe(" add");
  expect(suggestionWord("  add *.ts")).toBe("  add");
});
it("scans at most 5,000 entries in under one millisecond per lookup", () => {
  const rows = Array.from({ length: 5000 }, (_, i) => "command " + i);
  rows.push("extra command");
  const start = performance.now();
  for (let i = 0; i < 100; i++) expect(historySuffix("extra", rows, [])).toBe("");
  expect((performance.now() - start) / 100).toBeLessThan(1);
});
