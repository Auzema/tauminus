// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";

import type {
  ApprovalView,
  GuardApprovalEventView,
  GuardHelperStatusView,
  GuardInstallResultView,
  InstallOfferView,
  commands as wireCommands,
} from "./bindings.ts";

const commands = vi.hoisted(() => ({
  guardHelperStatus: vi.fn<typeof wireCommands.guardHelperStatus>(),
  guardHelperLogin: vi.fn<typeof wireCommands.guardHelperLogin>(),
  guardHelperInstall: vi.fn<typeof wireCommands.guardHelperInstall>(),
  guardReply: vi.fn<typeof wireCommands.guardReply>(),
  guardApprovals: vi.fn<typeof wireCommands.guardApprovals>(),
}));

const channels = vi.hoisted(() => [] as { onmessage: (value: unknown) => void }[]);

vi.mock("@tauri-apps/api/core", () => ({
  Channel: class {
    onmessage: (value: unknown) => void = () => {};
    constructor() {
      channels.push(this);
    }
  },
}));

vi.mock("./bindings.ts", () => ({ commands }));

const { applyApprovalEvent, approvalId, installRequest, replyTo, tauriGuard } =
  await import("./guard.ts");

function approval(id: string, patch: Partial<ApprovalView> = {}): ApprovalView {
  return {
    hostId: "web",
    run: "7",
    id,
    revision: "3",
    confirmRequired: false,
    agent: "0123456789abcdef0123456789abcdef",
    session: null,
    cwd: "/srv",
    command: "rm -rf build",
    findings: [{ rule: "recursive-delete", command: "rm -rf build" }],
    ...patch,
  };
}

const offer: InstallOfferView = {
  version: "0.5.0",
  sha256: "ab".repeat(32),
  size: 2048,
  account: "1000",
  path: "/home/a/.local/share/tauminus/guard/0.5.0/tauminus-guard",
  steps: [],
  lookups: [],
  confirmRequired: true,
  digest: "cd".repeat(32),
  update: false,
};

describe("the guard requests", () => {
  it("builds the install request from the digest of the offer as it was shown, and the typed name", () => {
    expect(installRequest("web", offer, "web")).toEqual({
      hostId: "web",
      digest: "cd".repeat(32),
      confirmName: "web",
    });
    expect(installRequest("web", offer).confirmName).toBeNull();
    // The offer holds no name to echo, only that one is wanted.
    expect(JSON.stringify(offer)).not.toContain('"web"');
  });

  it("answers an approval under the run, the id and the revision it named, with the typed name for an Allow", () => {
    expect(replyTo(approval("9", { revision: "5" }), "deny")).toEqual({
      hostId: "web",
      run: "7",
      id: "9",
      revision: "5",
      decision: "deny",
      confirmName: null,
    });
    expect(replyTo(approval("9"), "allow", "prod-db").confirmName).toBe("prod-db");
  });

  it("names a call by host, run and id, so two runs never share a name", () => {
    expect(approvalId(approval("1"))).not.toBe(approvalId(approval("1", { run: "8" })));
    expect(approvalId(approval("1"))).not.toBe(approvalId(approval("1", { hostId: "db" })));
    expect(approvalId(approval("1"))).toBe(approvalId(approval("1", { revision: "9" })));
  });

  it("keeps the pending calls: a request adds, a withdrawal removes, a close empties", () => {
    let pending = new Map<string, ApprovalView>();
    pending = applyApprovalEvent(pending, { kind: "request", approval: approval("1") });
    pending = applyApprovalEvent(pending, { kind: "request", approval: approval("2") });
    expect(pending.size).toBe(2);
    pending = applyApprovalEvent(pending, {
      kind: "withdrawn",
      hostId: "web",
      run: "7",
      id: "1",
      reason: "policy changed, ask again",
    });
    expect([...pending.values()].map((call) => call.id)).toEqual(["2"]);
    pending = applyApprovalEvent(pending, { kind: "closed" });
    expect(pending.size).toBe(0);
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
        reason: "The guard helper is not installed on this host. Install it to use agents here.",
        action: "install",
        offer,
        remove: null,
      },
      broker: { state: "none" },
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
    const request = installRequest("web", offer, "web");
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

  it("refuses a reply the backend refused, and says which way", async () => {
    commands.guardReply.mockResolvedValueOnce({ status: "ok", data: null });
    await expect(tauriGuard.reply(replyTo(approval("1"), "allow"))).resolves.toBeUndefined();
    commands.guardReply.mockResolvedValueOnce({
      status: "error",
      error: { code: "not_found", message: "That call has ended. The agent has to ask again." },
    });
    await expect(tauriGuard.reply(replyTo(approval("2"), "allow"))).rejects.toMatchObject({
      code: "not_found",
    });
    commands.guardReply.mockResolvedValueOnce({
      status: "error",
      error: { code: "not_allowed", message: "The policy changed. The agent has to ask again." },
    });
    await expect(tauriGuard.reply(replyTo(approval("3"), "deny"))).rejects.toMatchObject({
      code: "not_allowed",
    });
  });

  it("shares one backend stream, tells a late listener what waits once, and reopens after a close", async () => {
    commands.guardApprovals.mockResolvedValue({ status: "ok", data: null });
    const first: GuardApprovalEventView[] = [];
    const stopFirst = await tauriGuard.approvals((event) => first.push(event));
    expect(commands.guardApprovals).toHaveBeenCalledTimes(1);
    const channel = channels.at(-1);
    channel?.onmessage({ kind: "request", approval: approval("1") });
    channel?.onmessage({ kind: "request", approval: approval("2") });
    expect(first).toHaveLength(2);

    // A listener that joins later opens no second stream and gets each pending
    // call once.
    const second: GuardApprovalEventView[] = [];
    await tauriGuard.approvals((event) => second.push(event));
    expect(commands.guardApprovals).toHaveBeenCalledTimes(1);
    expect(second.map((event) => (event.kind === "request" ? event.approval.id : "?"))).toEqual([
      "1",
      "2",
    ]);

    // A withdrawn call is not told to a listener that joins after it.
    channel?.onmessage({
      kind: "withdrawn",
      hostId: "web",
      run: "7",
      id: "1",
      reason: "answered",
    });
    const third: GuardApprovalEventView[] = [];
    await tauriGuard.approvals((event) => third.push(event));
    expect(third.map((event) => (event.kind === "request" ? event.approval.id : "?"))).toEqual([
      "2",
    ]);

    // Stopping a listener stops its events.
    stopFirst();
    channel?.onmessage({ kind: "request", approval: approval("3") });
    expect(first).toHaveLength(3);
    expect(second).toHaveLength(4);

    // A ping shows the channel is alive and is told to nobody.
    const heard = second.length;
    channel?.onmessage({ kind: "alive" });
    expect(second).toHaveLength(heard);

    // The backend dropped the subscription: listeners hear it, and the next
    // listener opens another stream.
    channel?.onmessage({ kind: "closed" });
    expect(second.at(-1)).toEqual({ kind: "closed" });
    await tauriGuard.approvals(() => undefined);
    expect(commands.guardApprovals).toHaveBeenCalledTimes(2);
  });

  it("tries the stream again after a failed open", async () => {
    // A module of its own: the stream the tests above opened is not shared.
    vi.resetModules();
    const { tauriGuard: fresh } = await import("./guard.ts");
    commands.guardApprovals.mockReset();
    commands.guardApprovals.mockResolvedValueOnce({
      status: "error",
      error: { code: "limit_reached", message: "Too many approval subscriptions" },
    });
    await expect(fresh.approvals(() => undefined)).rejects.toMatchObject({
      code: "limit_reached",
    });
    commands.guardApprovals.mockResolvedValueOnce({ status: "ok", data: null });
    await expect(fresh.approvals(() => undefined)).resolves.toBeTypeOf("function");
    expect(commands.guardApprovals).toHaveBeenCalledTimes(2);
  });
});
