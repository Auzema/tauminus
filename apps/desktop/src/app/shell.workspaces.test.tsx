// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it } from "vitest";

import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSnippets } from "@/ipc/fake-snippets.ts";
import { fakeSync } from "@/ipc/fake-sync.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";

import { AppShell } from "./shell.ts";

const shells: AppShell[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

function shell(hosts = fakeHosts()): AppShell {
  const made = new AppShell({
    sessions: fakeSessions,
    hosts,
    vault: fakeVault(),
    snippets: fakeSnippets(() => []),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(made);
  return made;
}

describe("AppShell workspaces", () => {
  it("keeps a proxied connection as a local shell, and opens a deleted host as one", async () => {
    localStorage.removeItem("tauminus.workspaces");
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "db", address: "prompt.test" });
    const app = shell(hosts);
    await app.hosts.load();
    const db = app.hosts.getSnapshot().view.hosts[0]!;
    app.workspace.newTab({
      kind: "host",
      hostId: db.id,
      label: db.label,
      target: db.target!,
    });
    app.workspace.split("row", {
      kind: "ssh",
      target: {
        destination: { user: "me", host: "inner", port: 22 },
        route: { kind: "proxyCommand", command: "nc %h %p" },
      },
    });
    expect(app.saveWorkspace("ops")).toMatch(/me@inner.*local shell/u);
    const [saved] = app.workspaces.getSnapshot();
    expect(JSON.stringify(saved)).not.toContain("nc %h");

    await hosts.deleteHost(db.id);
    await app.hosts.load();
    await app.openWorkspace(saved!.id);
    expect(app.hosts.getSnapshot().notice).toMatch(/ops: a deleted host opened as a local shell/u);
    expect(app.workspace.focusedSpec()).toEqual({ kind: "local" });
  });

  it("waits for the saved hosts before it opens one, and never guesses", async () => {
    localStorage.removeItem("tauminus.workspaces");
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "db", address: "prompt.test" });
    const app = shell(hosts);
    await app.hosts.load();
    const db = app.hosts.getSnapshot().view.hosts[0]!;
    app.workspace.newTab({
      kind: "host",
      hostId: db.id,
      label: db.label,
      target: db.target!,
    });
    app.saveWorkspace("ops");
    const [saved] = app.workspaces.getSnapshot();

    // A new window, its host list not read yet.
    const fresh = shell(hosts);
    expect(fresh.hosts.getSnapshot().status).toBe("loading");
    await fresh.openWorkspace(saved!.id);
    expect(fresh.workspace.focusedSpec()).toMatchObject({
      kind: "host",
      hostId: db.id,
    });

    // One whose list failed opens nothing.
    const broken = shell({
      ...hosts,
      list: () => Promise.reject(new Error("disk")),
    });
    await broken.openWorkspace(saved!.id);
    expect(broken.workspace.getSnapshot().tabs).toHaveLength(0);
    expect(broken.hosts.getSnapshot().notice).toMatch(/not opened/u);
  });
});

describe("AppShell sync", () => {
  it("opens sync from the palette and retries a connect once reviews are done", async () => {
    const made = new AppShell({
      sessions: fakeSessions,
      hosts: fakeHosts(),
      vault: fakeVault(),
      sync: fakeSync(),
      userAgent: "test",
      storage: localStorage,
      root: document.documentElement,
      clipboard: undefined,
    });
    shells.push(made);
    expect(made.sync).toBeDefined();
    made.commands.run("sync.open");
    expect(made.legacy.isOpen("sync")).toBe(true);
    made.legacy.close("sync");
    let retried = 0;
    made.reviewSyncThen(() => (retried += 1), "db");
    expect(made.legacy.isOpen("sync")).toBe(true);
    // Another host accepted: the connect to `db` still waits.
    made.syncReviewed(["web"]);
    expect([made.legacy.isOpen("sync"), retried]).toEqual([true, 0]);
    made.syncReviewed(["web", "db"]);
    expect([made.legacy.isOpen("sync"), retried]).toEqual([false, 1]);
    // Closing without finishing drops the retry.
    made.reviewSyncThen(() => (retried += 1), "db");
    made.legacy.close("sync");
    made.syncReviewed(["db"]);
    expect(retried).toBe(1);
  });
});
