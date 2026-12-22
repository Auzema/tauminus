// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Workbench } from "@/app/workbench.ts";
import { Root } from "@/app/Root.tsx";
import { paneIds } from "@/features/workspace/layout.ts";
import { HOME_PROJECT, HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { fakeForwards } from "@/ipc/fake-forwards.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { FilesClient } from "@/ipc/files.ts";
import type { ForwardState, HostsClient } from "@/ipc/index.ts";
import "@/app/styles.css";

const PATIENT = { timeout: 5000 };
const waitFor = (check: () => unknown) => vi.waitFor(check, PATIENT);

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

/** A tunnel of `host` that listens now. */
function listening(host: string, rule: string): ForwardState {
  return {
    host,
    rule,
    port: 15432,
    transportConnected: true,
    starting: false,
    open: 0,
    total: 0,
    resets: 0,
    ended: null,
    phase: "active",
    failure: null,
    service: { state: "answering", at: null, cause: null },
    running: null,
    exposed: false,
    applying: false,
  };
}

async function setup(options: { tunnel?: boolean } = {}) {
  const hosts = fakeHosts();
  await hosts.saveHost({
    label: "work",
    address: "work.test",
    forwards: [
      {
        id: "pg",
        label: "Postgres",
        kind: "local",
        bind: "loopback",
        port: 15432,
        toHost: "db",
        toPort: 5432,
      },
    ],
  });
  await hosts.saveHost({ label: "other", address: "other.test" });
  let failure: string | undefined;
  let hold: Promise<void> | undefined;
  const saved: HostsClient = {
    ...hosts,
    deleteHost: async (id) => {
      await hold;
      if (failure !== undefined) {
        const message = failure;
        failure = undefined;
        throw new Error(message);
      }
      return hosts.deleteHost(id);
    },
  };
  const files = fakeFiles({ tickMs: 5_000 });
  const touched: string[] = [];
  let workId = "";
  const watched: FilesClient = {
    ...files,
    change: (id, change) => {
      touched.push(change.kind);
      return files.change(id, change);
    },
  };
  const app = new Workbench({
    sessions: fakeSessions,
    hosts: saved,
    vault: fakeVault(),
    files: watched,
    forwards: {
      ...fakeForwards(() => "ok"),
      status: async () => (options.tunnel ? [listening(workId, "pg")] : []),
    },
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(app);
  await app.hosts.load();
  await render(
    <div style={{ height: 600, width: 1200 }}>
      <Root shell={app} />
    </div>,
  );
  const host = app.hosts.getSnapshot().view.hosts.find((item) => item.label === "work")!;
  workId = host.id;
  return {
    app,
    host,
    files: watched,
    touched,
    hosts: {
      /** The next delete fails with `message` and leaves the host saved. */
      failNextDelete(message: string) {
        failure = message;
      },
      /** Deletes wait until the returned function runs. */
      holdDeletes(): () => void {
        let release!: () => void;
        hold = new Promise<void>((resolve) => {
          release = () => {
            hold = undefined;
            resolve();
          };
        });
        return release;
      },
    },
  };
}

const question = () => page.getByRole("dialog", { name: "Delete work from Tauminus?" });
const savedLabels = (app: Workbench) =>
  app.hosts.getSnapshot().view.hosts.map((item) => item.label);

describe("the question before a host is deleted", () => {
  it("asks nothing for a host that is not saved", async () => {
    const { app } = await setup();
    app.hostActions.askDeleteHost("nobody");
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(page.getByRole("dialog").elements()).toHaveLength(0);
  });

  it.each([false, true])(
    "deletes only the matching pane of a shared tab (host project: %s)",
    async (anchored) => {
      const { app, host } = await setup();
      const other = app.hosts.getSnapshot().view.hosts.find((item) => item.label === "other")!;
      if (!host.target || !other.target) throw new Error("missing SSH target");
      app.workspace.newTab(
        anchored ? { ...HOME_TERMINAL, host: host.id, project: "work-project" } : HOME_TERMINAL,
        {
          kind: "host",
          hostId: host.id,
          label: host.label,
          target: host.target,
        },
      );
      app.workspace.split("row", {
        kind: "host",
        hostId: other.id,
        label: other.label,
        target: other.target,
      });
      const shared = app.workspace.activeTab!;
      const survivor = shared.focused;
      await waitFor(() =>
        expect(
          app.hostActions.hostImpact(host.id, { kind: "ready", transfers: [] }).sessions,
        ).toEqual(["work"]),
      );
      expect(app.hostActions.hostImpact(host.id, { kind: "ready", transfers: [] }).tabs).toEqual(
        [],
      );
      app.hostActions.askDeleteHost(host.id);
      const dialog = question();
      const list = dialog.getByRole("list", { name: "Open on work" });
      await expect.element(list.getByText("work", { exact: true })).toBeVisible();
      expect(list.getByText("other", { exact: true }).elements()).toHaveLength(0);
      await dialog.getByRole("button", { name: "Delete host" }).click();
      await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
      const kept = app.workspace.getSnapshot().tabs.find((tab) => tab.id === shared.id)!;
      expect(paneIds(kept.root)).toEqual([survivor]);
      expect(kept.host).toBeNull();
      expect(app.tabs.tabPlace(kept).host).toBe(other.id);
      expect(app.workspace.terminal(survivor)?.spec).toMatchObject({ hostId: other.id });
    },
  );

  it("lists what is open by count and name, and puts Cancel first", async () => {
    const { app, host, files } = await setup({ tunnel: true });
    expect(app.tabs.connectHost(host).ok).toBe(true);
    const session = await files.open(host.id, () => Promise.resolve({ kind: "cancel" }));
    await files.download(session.id, "/home/ops/app.log", "/home/me", true);
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await expect.element(dialog).toBeVisible();
    const list = dialog.getByRole("list", { name: "Open on work" });
    await expect.element(list.getByText(/1 session/u)).toBeVisible();
    await expect.element(list.getByText(/1 tab/u)).toBeVisible();
    await expect.element(list.getByText("Postgres")).toBeVisible();
    await expect.element(list.getByText(/1 active tunnel/u)).toBeVisible();
    await expect.element(list.getByText("app.log")).toBeVisible();
    await expect.element(dialog.getByRole("button", { name: "Cancel" })).toHaveFocus();
    await expect
      .element(dialog.getByRole("button", { name: "Delete host" }))
      .toHaveClass(/tm-btn-danger/u);
  });

  it("says its open sessions end, and that the remote process is unverified", async () => {
    const { app, host } = await setup();
    app.tabs.connectHost(host);
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await expect
      .element(dialog.getByText(/open sessions end, and the remote process is unverified/u))
      .toBeVisible();
    // Nothing is kept for later, so the only choices are to delete or cancel.
    expect(dialog.getByText(/detach|keep|tmux|herdr/iu).elements()).toHaveLength(0);
    await expect.element(dialog.getByRole("button", { name: "Cancel" })).toBeVisible();
    await expect.element(dialog.getByRole("button", { name: "Delete host" })).toBeVisible();
  });

  it("deletes with one button when nothing is open on the host", async () => {
    const { app, host } = await setup();
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await expect
      .element(dialog.getByText(/No open sessions, tabs, tunnels or transfers/u))
      .toBeVisible();
    await dialog.getByRole("button", { name: "Delete host" }).click();
    await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
    expect(page.getByRole("dialog").elements()).toHaveLength(0);
  });

  it("asks nothing for a host whose delete is already under way", async () => {
    const { app, host, hosts } = await setup();
    const release = hosts.holdDeletes();
    const deleting = app.hosts.deleteHost(host.id);
    app.hostActions.askDeleteHost(host.id);
    expect(app.getState().deletingHost).toBeUndefined();
    release();
    await deleting;
    expect(savedLabels(app)).toEqual(["other"]);
  });

  it("deletes nothing when cancelled", async () => {
    const { app, host } = await setup();
    app.tabs.connectHost(host);
    const tabs = app.workspace.getSnapshot().tabs.length;
    app.hostActions.askDeleteHost(host.id);
    await question().getByRole("button", { name: "Cancel" }).click();
    expect(page.getByRole("dialog").elements()).toHaveLength(0);
    expect(savedLabels(app)).toContain("work");
    expect(app.workspace.getSnapshot().tabs).toHaveLength(tabs);
  });
});

/** A host with one open terminal, and the dialog's clients. */
async function withTerminal() {
  const made = await setup();
  expect(made.app.tabs.connectHost(made.host).ok).toBe(true);
  await waitFor(() =>
    expect(
      made.app.hostActions.hostImpact(made.host.id, { kind: "ready", transfers: [] }).sessions,
    ).toHaveLength(1),
  );
  return made;
}

describe("deleting a host with open work", () => {
  it("closes the host's tabs and changes no file on the host", async () => {
    const { app, host, touched } = await withTerminal();
    const tabs = app.workspace.getSnapshot().tabs.length;
    app.hostActions.askDeleteHost(host.id);
    await question().getByRole("button", { name: "Delete host" }).click();
    await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
    expect(touched).toEqual([]);
    expect(app.workspace.getSnapshot().tabs.length).toBeLessThan(tabs);
  });

  it("keeps the host's tabs when the delete fails and the host stays", async () => {
    const { app, host, hosts } = await withTerminal();
    const tabs = app.workspace.getSnapshot().tabs.length;
    hosts.failNextDelete("the host list could not be saved");
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await dialog.getByRole("button", { name: "Delete host" }).click();
    await expect
      .element(dialog.getByRole("alert"))
      .toMatchTextContent(/the host list could not be saved/u);
    expect(savedLabels(app)).toContain("work");
    expect(app.workspace.getSnapshot().tabs).toHaveLength(tabs);
    // Asked again, it deletes.
    await dialog.getByRole("button", { name: "Delete host" }).click();
    await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
    expect(app.workspace.getSnapshot().tabs.length).toBeLessThan(tabs);
  });

  it("shows Home once the host that was shown is gone", async () => {
    const { app, host } = await withTerminal();
    expect(app.tabs.tabPlace(app.workspace.activeTab!).host).toBe(host.id);
    app.hostActions.askDeleteHost(host.id);
    await question().getByRole("button", { name: "Delete host" }).click();
    await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
    const { pickedProject, pickedHost } = app.getState();
    expect(pickedHost).toBeUndefined();
    expect(pickedProject === undefined || pickedProject === HOME_PROJECT).toBe(true);
    expect(app.workspace.getSnapshot().tabs.some((tab) => tab.host === host.id)).toBe(false);
  });
});
