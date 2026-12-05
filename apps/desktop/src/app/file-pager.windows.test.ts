// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, it } from "vitest";
import { filePagerCommand } from "./file-pager.ts";

it.skipIf(process.platform !== "win32")(
  "runs the generated pager command through cmd.exe",
  async () => {
    const root = mkdtempSync(join(tmpdir(), "tauminus-cmd-pager-"));
    try {
      const name = "O\u2019Brien.txt";
      const content = "first\r\nsecond\tcolumn\r\n\u{1f642}";
      writeFileSync(join(root, name), content);
      const command = await filePagerCommand(root, name);
      expect(command.length).toBeLessThan(8191);
      const result = spawnSync("cmd.exe", ["/d", "/c", command], {
        windowsVerbatimArguments: true,
        cwd: tmpdir(),
        timeout: 15000,
      });
      expect(result.error).toBeUndefined();
      expect({ status: result.status, stderr: result.stderr.toString() }).toEqual({
        status: 0,
        stderr: "",
      });
      expect(result.stdout).toEqual(Buffer.from(content));
    } finally {
      rmSync(root, { recursive: true, force: true });
    }
  },
  25000,
);
