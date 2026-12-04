// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import { describe, expect, it } from "vitest";
import { environmentSummary } from "./preflight-summary.ts";
describe("environment check summary", () => {
  it("keeps unsupported distinct from successful checks", () => {
    expect(
      environmentSummary("Windows host", [
        {
          group: "shells",
          status: "unsupported",
          reason: "Windows SSH login shell is unsupported",
          data: [],
        },
      ]),
    ).toBe("Windows host: Unsupported: shells: Windows SSH login shell is unsupported");
  });
  it("shows failed reasons and discovered versions", () => {
    expect(
      environmentSummary("Host", [
        { group: "os", status: "failed", reason: "not connected", data: [] },
      ]),
    ).toContain("Check failed: os: not connected");
    expect(
      environmentSummary("Host", [
        { group: "shells", status: "found", reason: null, data: [{ name: "zsh", version: "5.9" }] },
      ]),
    ).toBe("Host: shells: zsh (5.9)");
  });
});
