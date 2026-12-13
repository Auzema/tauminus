// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { beforeEach, expect, it } from "vitest";

import {
  FakeGuard,
  ENDPOINT,
  HELPER_PATH,
  PUBLISH_UNSUPPORTED_REASON,
  SHA256,
  VERSION,
  WINDOWS_REASON,
} from "./fake-guard.ts";
import { type InstallOfferView, installRequest } from "./guard.ts";

let guard: FakeGuard;

async function offer(hostId = "web"): Promise<InstallOfferView> {
  const status = await guard.helperStatus(hostId);
  if (status.helper.state !== "unavailable" || status.helper.offer === null) {
    throw new Error("no offer");
  }
  return status.helper.offer;
}

beforeEach(() => {
  guard = new FakeGuard();
});

it("offers the install of a host with no helper, with the reason and the action", async () => {
  const status = await guard.helperStatus("web");
  expect(status.helper).toMatchObject({
    state: "unavailable",
    code: "not-installed",
    action: "install",
  });
  expect(await offer()).toMatchObject({ sha256: SHA256, update: false });
});

it("offers an update when an older helper is there, and keeps the older one", async () => {
  guard.setHost("web", { older: "0.0.5" });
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
  // Another digest, or what would be installed changed after the offer.
  const forged = await guard.installHelper({
    ...installRequest("web", shown),
    digest: "0".repeat(64),
  });
  expect(forged).toMatchObject({ installed: false, kind: "rejected" });
  guard.changeOffer("web");
  const stale = await guard.installHelper(installRequest("web", shown));
  expect(stale).toMatchObject({ installed: false, kind: "rejected" });
  expect(guard.consents).toEqual([]);
  expect(guard.written).toEqual([]);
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

it("explains the local Windows helper and refuses installation on a saved host", async () => {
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
  expect(WINDOWS_REASON).toContain("on this computer only");
  const result = await guard.installHelper({
    hostId: "pc",
    digest: "0".repeat(64),
  });
  expect(result).toMatchObject({ installed: false, kind: "rejected" });
  expect(guard.written).toEqual([]);
});
