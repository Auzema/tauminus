// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";

import type {
  GuardHelperStatusView,
  GuardInstallResultView,
  InstallOfferView,
  commands as wireCommands,
} from "./bindings.ts";

const commands = vi.hoisted(() => ({
  guardHelperStatus: vi.fn<typeof wireCommands.guardHelperStatus>(),
  guardHelperLogin: vi.fn<typeof wireCommands.guardHelperLogin>(),
  guardHelperInstall: vi.fn<typeof wireCommands.guardHelperInstall>(),
}));

vi.mock("./bindings.ts", () => ({ commands }));

const { installRequest, tauriGuard } = await import("./guard.ts");

const offer: InstallOfferView = {
  version: "0.5.0",
  sha256: "ab".repeat(32),
  size: 2048,
  account: "1000",
  path: "/home/a/.local/share/tauminus/guard/0.5.0/tauminus-guard",
  steps: [],
  lookups: [],
  digest: "cd".repeat(32),
  update: false,
};

describe("the guard requests", () => {
  it("builds the install request from the digest of the offer as it was shown", () => {
    expect(installRequest("web", offer)).toEqual({
      hostId: "web",
      digest: "cd".repeat(32),
    });
  });
});

describe("tauriGuard", () => {
  it("reads the helper status and installs through the backend, as it answers", async () => {
    const status: GuardHelperStatusView = {
      hostId: "web",
      login: { binding: "b1", endpoint: "dev@web.lan:22", via: ["jump@bastion.lan:22"] },
      helper: {
        state: "unavailable",
        code: "not-installed",
        reason: "The guard helper is not installed on this host.",
        action: "install",
        offer,
        remove: null,
      },
    };
    commands.guardHelperStatus.mockResolvedValueOnce({ status: "ok", data: status });
    await expect(tauriGuard.helperStatus("web")).resolves.toEqual(status);
    expect(commands.guardHelperStatus).toHaveBeenCalledWith("web");

    commands.guardHelperLogin.mockResolvedValueOnce({ status: "ok", data: status.login });
    await expect(tauriGuard.helperLogin("web")).resolves.toEqual(status.login);
    expect(commands.guardHelperLogin).toHaveBeenCalledWith("web");

    const result: GuardInstallResultView = {
      installed: true,
      kind: "installed",
      message: "Guard helper 0.5.0 is installed.",
    };
    commands.guardHelperInstall.mockResolvedValueOnce({ status: "ok", data: result });
    const request = installRequest("web", offer);
    await expect(tauriGuard.installHelper(request)).resolves.toEqual(result);
    expect(commands.guardHelperInstall).toHaveBeenCalledWith(request);
  });

  it("raises the backend's error with its code", async () => {
    commands.guardHelperStatus.mockResolvedValueOnce({
      status: "error",
      error: { code: "store_failed", message: "the guard is unavailable" },
    });
    await expect(tauriGuard.helperStatus("web")).rejects.toMatchObject({
      code: "store_failed",
      message: "the guard is unavailable",
    });
  });
});
