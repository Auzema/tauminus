// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeMigrationNotice, fakeMigrationNoticeControls } from "@/ipc/fake-migration-notice.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";

const shells: Workbench[] = [];
afterEach(() => {
  for (const shell of shells.splice(0)) shell.dispose();
  fakeMigrationNoticeControls.set(null);
});

function noticeShell() {
  const app = new Workbench({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    migrationNotice: fakeMigrationNotice,
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(app);
  return app;
}

describe("the notice for dropped settings", () => {
  const TEXT = "This version dropped a setting.";

  it("stays until it is dismissed, through a close and a reopen", async () => {
    fakeMigrationNoticeControls.set(TEXT);
    const first = noticeShell();
    await vi.waitFor(() => expect(first.migration?.getSnapshot()).toBe(TEXT));
    // Shown, and not acknowledged: nothing told the backend.
    expect(fakeMigrationNoticeControls.calls).toEqual(["get"]);
    // The window closes with the sidebar hidden. The next start shows it.
    first.dispose();
    const second = noticeShell();
    await vi.waitFor(() => expect(second.migration?.getSnapshot()).toBe(TEXT));
    expect(fakeMigrationNoticeControls.calls).toEqual(["get", "get"]);
    // No other notice replaces the words.
    second.hosts.notify("Something else");
    expect(second.migration?.getSnapshot()).toBe(TEXT);
  });

  it("is gone after the dismissal, which tells the backend once", async () => {
    fakeMigrationNoticeControls.set(TEXT);
    const app = noticeShell();
    await vi.waitFor(() => expect(app.migration?.getSnapshot()).toBe(TEXT));
    await Promise.all([app.migration?.dismiss(), app.migration?.dismiss()]);
    expect(app.migration?.getSnapshot()).toBeUndefined();
    expect(fakeMigrationNoticeControls.calls).toEqual(["get", "dismiss"]);
    const again = noticeShell();
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(again.migration?.getSnapshot()).toBeUndefined();
  });
  it("dismisses the notice on screen, never one stored after it", async () => {
    fakeMigrationNoticeControls.set(TEXT, "a");
    const app = noticeShell();
    await vi.waitFor(() => expect(app.migration?.getSnapshot()).toBe(TEXT));
    // A host reload stores another report while A is on screen, and the
    // view has not read it yet.
    const later = `${TEXT} (another host)`;
    fakeMigrationNoticeControls.set(later, "b");
    await app.migration?.dismiss();
    expect(app.migration?.getSnapshot()).toBeUndefined();
    // B was not dismissed: it is there for the next read, and shows.
    await app.migration?.load();
    expect(app.migration?.getSnapshot()).toBe(later);
    // The one on screen, dismissed with its own identity, goes for good.
    await app.migration?.dismiss();
    await app.migration?.load();
    expect(app.migration?.getSnapshot()).toBeUndefined();
  });
});
