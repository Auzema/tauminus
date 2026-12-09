// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { beforeEach, expect, it } from "vitest";

import {
  FakeGuard,
  ENDPOINT,
  HELPER_PATH,
  MAX_HELD,
  MAX_STREAMS,
  PUBLISH_UNSUPPORTED_REASON,
  SHA256,
  VERSION,
  WINDOWS_REASON,
} from "./fake-guard.ts";
import {
  type ApprovalView,
  type GuardApprovalEventView,
  type InstallOfferView,
  installRequest,
  replyTo,
} from "./guard.ts";

const AGENT = "0123456789abcdef0123456789abcdef";
const call = { agent: AGENT, cwd: "/srv", command: "rm -rf build" };

let guard: FakeGuard;
let events: GuardApprovalEventView[];

async function offer(hostId = "web"): Promise<InstallOfferView> {
  const status = await guard.helperStatus(hostId);
  if (status.helper.state !== "unavailable" || status.helper.offer === null) {
    throw new Error("no offer");
  }
  return status.helper.offer;
}

async function installed(hostId = "web"): Promise<void> {
  const result = await guard.installHelper(installRequest(hostId, await offer(hostId)));
  expect(result.installed).toBe(true);
}

function requests(): ApprovalView[] {
  return events.flatMap((event) => (event.kind === "request" ? [event.approval] : []));
}

beforeEach(async () => {
  guard = new FakeGuard();
  events = [];
  await guard.approvals((event) => events.push(event));
});

it("offers the install of a host with no helper, with the reason and the action", async () => {
  const status = await guard.helperStatus("web");
  expect(status.broker).toEqual({ state: "none" });
  expect(status.helper).toMatchObject({
    state: "unavailable",
    code: "not-installed",
    action: "install",
  });
  expect(await offer()).toMatchObject({ sha256: SHA256, update: false, confirmRequired: false });
});

it("offers an update when an older helper is there, and keeps the older one", async () => {
  guard.setHost("web", { older: "0.0.2" });
  const status = await guard.helperStatus("web");
  expect(status.helper).toMatchObject({ code: "too-old", action: "update" });
  expect((await offer()).update).toBe(true);
});

it("records the consent before the first byte is written, and writes nothing without it", async () => {
  expect(guard.consents).toEqual([]);
  const result = await guard.installHelper(installRequest("web", await offer()));
  expect(result).toMatchObject({ installed: true, kind: "installed" });
  expect(guard.consents).toHaveLength(1);
  expect(guard.consents[0]).toMatchObject({ hostId: "web", sha256: SHA256, version: VERSION });
  expect(guard.written).toEqual(["web"]);
  expect(guard.consentedBeforeWrite).toEqual([true]);
  expect((await guard.helperStatus("web")).helper.state).toBe("installed");
});

it("refuses an install that is not what the user saw, and writes and records nothing", async () => {
  const shown = await offer();
  // Another digest, or the policy changed after the offer.
  const forged = await guard.installHelper({
    ...installRequest("web", shown),
    digest: "0".repeat(64),
  });
  expect(forged).toMatchObject({ installed: false, kind: "rejected" });
  guard.changePolicy("web");
  const stale = await guard.installHelper(installRequest("web", shown));
  expect(stale).toMatchObject({ installed: false, kind: "rejected" });
  expect(guard.consents).toEqual([]);
  expect(guard.written).toEqual([]);
});

it("asks for the typed host name of a guarded host and never hands it out", async () => {
  guard.setHost("web", { confirmName: "prod-web-1" });
  const shown = await offer();
  expect(shown.confirmRequired).toBe(true);
  expect(JSON.stringify(shown)).not.toContain("prod-web-1");
  const results = await Promise.all(
    [null, "db", "PROD-WEB-1"].map((typed) =>
      guard.installHelper(installRequest("web", shown, typed)),
    ),
  );
  expect(results.map((result) => result.kind)).toEqual(["rejected", "rejected", "rejected"]);
  expect(guard.written).toEqual([]);
  expect((await guard.installHelper(installRequest("web", shown, "prod-web-1"))).installed).toBe(
    true,
  );
});

it("removes an upload whose checksum differs and reports it", async () => {
  guard.corruptNextUpload();
  const result = await guard.installHelper(installRequest("web", await offer()));
  expect(result).toMatchObject({ installed: false, kind: "corrupted" });
  expect(result.message).toContain("corrupted");
  expect(guard.written).toEqual([]);
  expect((await guard.helperStatus("web")).helper.state).toBe("unavailable");
  // The next install is clean.
  expect((await guard.installHelper(installRequest("web", await offer()))).installed).toBe(true);
});

it("reports a noexec home as unsupported with the reason", async () => {
  guard.setHost("web", { noExec: true });
  const result = await guard.installHelper(installRequest("web", await offer()));
  expect(result).toMatchObject({ installed: false, kind: "noExec" });
  expect(result.message).toContain("noexec");
  expect(guard.written).toEqual([]);
});

it("never replaces a file that fails its check: no offer, the manual step, a refused install", async () => {
  const seen = await offer();
  guard.setHost("web", { checkFailed: true });
  const status = await guard.helperStatus("web");
  expect(status.helper).toMatchObject({
    state: "unavailable",
    code: "check-failed",
    action: null,
    offer: null,
    remove: { target: ENDPOINT, path: HELPER_PATH, command: `rm '${HELPER_PATH}'` },
  });
  const result = await guard.installHelper(installRequest("web", seen));
  expect(result).toMatchObject({ installed: false, kind: "rejected" });
  expect(result.message).toContain("left as it is");
  expect(guard.consents).toEqual([]);
  expect(guard.written).toEqual([]);
});

it("reports a server without hardlink@openssh.com as unsupported with no install", async () => {
  const seen = await offer();
  guard.setHost("web", { hardlink: false });
  const result = await guard.installHelper(installRequest("web", seen));
  expect(result).toMatchObject({ installed: false, kind: "publishUnsupported" });
  expect(result.message).toContain("hardlink@openssh.com");
  expect(guard.written).toEqual([]);
  expect((await guard.helperStatus("web")).helper).toMatchObject({
    code: "publish-unsupported",
    reason: PUBLISH_UNSUPPORTED_REASON,
    action: null,
    offer: null,
    remove: null,
  });
});

it("says on a Windows host that agents are unavailable on guarded hosts and why", async () => {
  guard.setHost("pc", { windows: true });
  const status = await guard.helperStatus("pc");
  expect(status.helper).toMatchObject({
    state: "unavailable",
    code: "windows-host",
    reason: WINDOWS_REASON,
    action: null,
    offer: null,
    remove: null,
  });
  expect(WINDOWS_REASON).toContain("guarded Windows host");
  const result = await guard.installHelper({
    hostId: "pc",
    digest: "0".repeat(64),
    confirmName: null,
  });
  expect(result).toMatchObject({ installed: false, kind: "rejected" });
  expect(guard.written).toEqual([]);
});

it("holds nothing without a live broker", async () => {
  expect(() => guard.hold("web", call)).toThrow("the broker is not live");
  await installed();
  expect(() => guard.hold("web", call)).toThrow("the broker is not live");
});

it("delivers a request once to each listener, and a late one hears what waits", async () => {
  await installed();
  guard.startBroker("web");
  const held = guard.hold("web", call);
  expect(requests()).toEqual([held]);
  const late: GuardApprovalEventView[] = [];
  await guard.approvals((event) => late.push(event));
  expect(late).toEqual([{ kind: "request", approval: held }]);
  guard.hold("web", call);
  expect(requests()).toHaveLength(2);
  expect(late).toHaveLength(2);
});

it("answers a call once and refuses a reply for an id that names nothing", async () => {
  await installed();
  guard.startBroker("web");
  const held = guard.hold("web", call);
  await Promise.all(
    [
      { ...replyTo(held, "allow"), id: "77" },
      { ...replyTo(held, "allow"), run: "999" },
      { ...replyTo(held, "allow"), hostId: "db" },
    ].map((unknown) => expect(guard.reply(unknown)).rejects.toMatchObject({ code: "not_found" })),
  );
  expect(guard.answers).toEqual([]);
  await expect(guard.reply({ ...replyTo(held, "allow"), revision: "2" })).rejects.toMatchObject({
    code: "not_allowed",
  });
  await guard.reply(replyTo(held, "deny"));
  expect(guard.answers).toHaveLength(1);
  await expect(guard.reply(replyTo(held, "deny"))).rejects.toMatchObject({ code: "not_found" });
  expect(events.at(-1)).toMatchObject({ kind: "withdrawn", reason: "answered" });
});

it("denies the held call on a policy change and tells the agent to ask again", async () => {
  await installed();
  guard.startBroker("web");
  const held = guard.hold("web", call);
  guard.changePolicy("web");
  expect(events.at(-1)).toEqual({
    kind: "withdrawn",
    hostId: "web",
    run: held.run,
    id: held.id,
    reason: "policy changed, ask again",
  });
  await expect(guard.reply(replyTo(held, "allow"))).rejects.toMatchObject({ code: "not_found" });
  expect(guard.answers).toEqual([]);
  // A call under the new revision carries it.
  const fresh = guard.hold("web", call);
  expect(fresh.revision).toBe("2");
});

it("withdraws every call when the channel closes and replays nothing on a new one", async () => {
  await installed();
  guard.startBroker("web");
  const held = guard.hold("web", call);
  guard.loseLink("web");
  expect(events.at(-1)).toMatchObject({ kind: "withdrawn", reason: "guard link lost" });
  expect(() => guard.hold("web", call)).toThrow("the broker is not live");
  await expect(guard.reply(replyTo(held, "allow"))).rejects.toMatchObject({ code: "not_found" });
  const before = requests().length;
  guard.startBroker("web");
  // The old call is not shown again, and its id names nothing on the new run.
  expect(requests()).toHaveLength(before);
  const late: GuardApprovalEventView[] = [];
  await guard.approvals((event) => late.push(event));
  expect(late).toEqual([]);
  await expect(guard.reply(replyTo(held, "allow"))).rejects.toMatchObject({ code: "not_found" });
  const fresh = guard.hold("web", call);
  expect(fresh.run).not.toBe(held.run);
});

it("holds at most 16 calls per host", async () => {
  await installed();
  guard.startBroker("web");
  for (let n = 0; n < MAX_HELD; n += 1) guard.hold("web", call);
  expect(() => guard.hold("web", call)).toThrow("16 calls already wait");
});

it("replaces the oldest subscription at the limit, and the newest gets what waits", async () => {
  await installed();
  guard.startBroker("web");
  const held = guard.hold("web", call);
  const heard: GuardApprovalEventView[][] = [];
  // More subscriptions than the limit, with no event between them: none is refused.
  for (let n = 0; n < MAX_STREAMS * 3; n += 1) {
    const mine: GuardApprovalEventView[] = [];
    heard.push(mine);
    // oxlint-disable-next-line no-await-in-loop -- each subscription is made after the one before
    await guard.approvals((event) => mine.push(event));
  }
  expect(heard.at(-1)).toEqual([{ kind: "request", approval: held }]);
  // The oldest were told they were replaced.
  expect(heard[1]?.at(-1)).toEqual({ kind: "closed" });
  // The newest hears the next call.
  guard.hold("web", call);
  expect(heard.at(-1)).toHaveLength(2);
});

it("asks for the typed name on an Allow where the host asks for it, and never on a Deny", async () => {
  guard.setHost("web", { confirmName: "prod-web-1" });
  const shown = await offer();
  await guard.installHelper(installRequest("web", shown, "prod-web-1"));
  guard.startBroker("web");
  const held = guard.hold("web", call);
  expect(held.confirmRequired).toBe(true);
  for (const typed of [null, "web", "PROD-WEB-1"]) {
    // oxlint-disable-next-line no-await-in-loop -- one refusal after the other
    await expect(guard.reply(replyTo(held, "allow", typed))).rejects.toMatchObject({
      code: "needs_confirmation",
    });
  }
  expect(guard.answers).toEqual([]);
  await guard.reply(replyTo(held, "allow", "prod-web-1"));
  const second = guard.hold("web", call);
  await guard.reply(replyTo(second, "deny"));
  expect(guard.answers.map((answer) => answer.decision)).toEqual(["allow", "deny"]);
});

it("tells every listener when the backend drops the subscriptions", async () => {
  guard.dropListeners();
  expect(events.at(-1)).toEqual({ kind: "closed" });
  await installed();
  guard.startBroker("web");
  guard.hold("web", call);
  // The dropped listener hears nothing more.
  expect(events.filter((event) => event.kind === "request")).toHaveLength(0);
});
