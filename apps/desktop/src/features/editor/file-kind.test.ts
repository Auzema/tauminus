// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import { expect, it } from "vitest";
import { binaryKind, isArchive, saveErrorCause } from "./file-kind.ts";

it("names a binary file's kind from its name", () => {
  expect(binaryKind("backup.tar.gz")).toBe("Compressed tar archive");
  expect(binaryKind("dump.GZ")).toBe("Gzip archive");
  expect(binaryKind("app.jar")).toBe("Archive");
  expect(binaryKind("logo.webp")).toBe("Image");
  expect(binaryKind("state.db")).toBe("Database file");
  expect(binaryKind("main.wasm")).toBe("Compiled binary");
  expect(binaryKind("blob")).toBe("Binary file");
  expect(isArchive("a.tgz")).toBe(true);
  expect(isArchive("a.png")).toBe(false);
});

it("keeps the cause of a failed save and drops the path it repeats", () => {
  expect(saveErrorCause("Permission denied: /srv/app/config.yml")).toBe("Permission denied");
  expect(saveErrorCause("Access is denied: C:\\work\\a.txt.")).toBe("Access is denied");
  expect(saveErrorCause("No space left on device.")).toBe("No space left on device");
  expect(saveErrorCause("  Host went away: retry later ")).toBe("Host went away: retry later");
});
