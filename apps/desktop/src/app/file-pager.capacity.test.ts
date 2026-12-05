// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { closeSync, mkdtempSync, openSync, rmSync, writeSync } from "node:fs";
import { join } from "node:path";
import { expect, it } from "vitest";
import { filePagerCommand } from "./file-pager.ts";

const run = process.platform === "linux" && process.env["TAUMINUS_TEST_PAGER_TMPFS"] === "1";

it.runIf(run)(
  "pages 200 MiB with only 300 MiB of temporary space",
  async () => {
    const base = mkdtempSync(join(process.cwd(), ".pager-capacity-"));
    try {
      const input = join(base, "data");
      const block = Buffer.alloc(1024 * 1024, 0x61);
      const digest = createHash("sha256");
      const fd = openSync(input, "wx");
      try {
        for (let i = 0; i < 200; i++) {
          writeSync(fd, block);
          digest.update(block);
        }
      } finally {
        closeSync(fd);
      }
      // A private mount namespace isolates the quota from the machine's actual /tmp.
      // Run this opt-in test with mount privileges or unprivileged user namespaces.
      const command = await filePagerCommand(base, "data");
      const output = join(base, "checksum");
      const result = spawnSync(
        "unshare",
        [
          ...(process.getuid?.() === 0 ? [] : ["--user", "--map-root-user"]),
          "--mount",
          "--propagation",
          "private",
          "sh",
          "-ec",
          'mount -t tmpfs -o size=300M,mode=1777 tmpfs /tmp; sh -c "$1" | sha256sum > "$2"; cat "$2"; test -z "$(ls -A /tmp)"',
          "sh",
          command,
          output,
        ],
        { encoding: "utf8", timeout: 120000 },
      );
      expect(result.error).toBeUndefined();
      expect([result.status, result.stderr]).toEqual([0, ""]);
      expect(result.stdout.trim().split(/\s+/u)[0]).toBe(digest.digest("hex"));
    } finally {
      rmSync(base, { recursive: true, force: true });
    }
  },
  150000,
);
