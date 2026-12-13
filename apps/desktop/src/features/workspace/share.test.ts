// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { ShareStore, TEAM, inviteMatches, resolveInvitee, sharingStatus } from "./share.ts";

describe("share", () => {
  it("finds team members by name or email with accents ignored", () => {
    expect(inviteMatches("thao", TEAM, []).map((m) => m.name)).toEqual(["Thảo"]);
    expect(inviteMatches("TRAN", TEAM, []).map((m) => m.name)).toEqual(["Minh"]);
    expect(inviteMatches("", TEAM, ["Linh"]).map((m) => m.name)).toEqual(["Minh", "Quang", "Thảo"]);
  });

  it("refuses an email outside the team, a name taken twice and a name that matches none", () => {
    expect(resolveInvitee("someone@else.org", TEAM, [])).toEqual({
      error: "Choose an example team member for this preview.",
    });
    expect(resolveInvitee("Linh", TEAM, ["Linh"])).toEqual({
      error: "Linh is already in the preview",
    });
    expect(resolveInvitee("zz", TEAM, [])).toEqual({ error: "No team member matches “zz”" });
    expect(resolveInvitee("  ", TEAM, [])).toBeNull();
    expect(resolveInvitee("quang@example.com", TEAM, [])).toEqual({ member: TEAM[2] });
  });

  it("keeps proposed invites and roles local and clears them when the preview ends", () => {
    const store = new ShareStore();
    store.start("pane-1", { scope: "now", linkExpiry: "1h" });
    store.act("pane-1", { t: "invite", name: "Linh", role: "view" });
    store.act("pane-1", { t: "invite", name: "Linh", role: "control" });
    expect(store.get("pane-1")).toEqual({
      active: true,
      scope: "now",
      linkExpiry: "1h",
      invitees: [{ name: "Linh", role: "view" }],
    });
    store.act("pane-1", { t: "role", name: "Linh", role: "control" });
    expect(store.get("pane-1")?.invitees).toEqual([{ name: "Linh", role: "control" }]);
    store.act("pane-1", { t: "end" });
    store.act("pane-1", { t: "invite", name: "Minh", role: "view" });
    expect(store.get("pane-1")).toMatchObject({ active: false, invitees: [] });
    expect(store.active()).toEqual([]);
  });

  it("keeps independent previews for each pane in the window", () => {
    const store = new ShareStore();
    let calls = 0;
    store.subscribe(() => calls++);
    store.start("pane-1", { scope: "start", linkExpiry: "7d" });
    store.start("pane-2", { scope: "now", linkExpiry: "1h" });
    expect(store.get("pane-1")).toMatchObject({ scope: "start", linkExpiry: "7d", active: true });
    store.act("pane-2", { t: "end" });
    expect(store.active()).toEqual(["pane-1"]);
    expect(sharingStatus(store.active().length)).toBe("1 sharing preview");
    expect(calls).toBe(3);
  });
});
