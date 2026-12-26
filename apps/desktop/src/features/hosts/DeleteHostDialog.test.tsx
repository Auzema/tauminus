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
import type { ForwardState, HostsClient, LiveSessionView, SessionEvents } from "@/ipc/index.ts";
import "@/app/styles.css";

const PATIENT = { timeout: 5000 };
const waitFor = (check: () => unknown) => vi.waitFor(check, PATIENT);

/** What `hostImpact` is given when no transfer and no kept terminal was read. */
const NOTHING_READ = [
  { kind: "ready", transfers: [] },
  { kind: "ready", sessions: [] },
] as const;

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

/** A terminal that `hostId` keeps running. */
function keptOn(hostId: string, id: string): LiveSessionView {
  return {
    id,
    kind: "ssh",
    hostId,
    outlives: true,
    runsAgent: false,
    agent: null,
    end: null,
    seen: false,
  };
}

async function setup(
  options: { tunnel?: boolean; address?: string; list?: () => Promise<LiveSessionView[]> } = {},
) {
  const hosts = fakeHosts();
  await hosts.saveHost({
    label: "work",
    address: options.address ?? "work.test",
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
  const events: SessionEvents[] = [];
  const app = new Workbench({
    sessions: {
      ...fakeSessions,
      open: (spec, size, on) => {
        if (spec.kind === "host") events.push(on);
        return fakeSessions.open(spec, size, on);
      },
      ...(options.list && { list: options.list }),
    },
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
    /** What each terminal on a host listens with. */
    events,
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
      const { app, host } = await setup({ address: "reconnect.test" });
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
        expect(app.hostActions.hostImpact(host.id, ...NOTHING_READ).sessions).toEqual(["work"]),
      );
      expect(app.hostActions.hostImpact(host.id, ...NOTHING_READ).tabs).toEqual([]);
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
    const { app, host, files } = await setup({ tunnel: true, address: "reconnect.test" });
    expect(app.tabs.connectHost(host).ok).toBe(true);
    const session = await files.open(host.id, () => Promise.resolve({ kind: "cancel" }));
    await files.copyFile({
      from: session.id,
      path: "/home/ops/app.log",
      to: null,
      into: "/home/me",
      name: "app.log",
      replace: null,
    });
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
    const { app, host } = await setup({ address: "reconnect.test" });
    app.tabs.connectHost(host);
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await expect
      .element(dialog.getByText(/open sessions end, and the remote process is unverified/u))
      .toBeVisible();
    // Nothing is kept for later, so the only choices are to delete or cancel.
    expect(dialog.getByText(/detach|keep/iu).elements()).toHaveLength(0);
    await expect.element(dialog.getByRole("button", { name: "Cancel" })).toBeVisible();
    await expect.element(dialog.getByRole("button", { name: "Delete host" })).toBeVisible();
  });

  it("says of a terminal kept on the host that it is ended there", async () => {
    const { app, host, events } = await setup({ address: "reconnect.test" });
    app.tabs.connectHost(host);
    const paneId = paneIds(app.workspace.activeTab!.root)[0]!;
    await waitFor(() => expect(app.workspace.terminal(paneId)?.getStatus().kind).toBe("running"));
    expect(app.tabs.closingPane(paneId)).toMatchObject({ live: true, kept: false });
    events[0]!.onAnswered!();
    expect(app.tabs.closingPane(paneId)).toMatchObject({ live: true, kept: true, away: false });
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await expect
      .element(
        dialog.getByText(
          /Terminals kept on work are ended after .* go on there and Tauminus no longer knows them\./u,
        ),
      )
      .toBeVisible();
    expect(dialog.getByText(/unverified/u).elements()).toHaveLength(0);
    await dialog.getByRole("button", { name: "Cancel" }).click();

    events[0]!.onAway!(true);
    expect(app.tabs.closingPane(paneId)).toMatchObject({ live: true, kept: true, away: true });
  });

  it("lists a terminal kept on the host that has no tab", async () => {
    let answer!: (list: LiveSessionView[]) => void;
    const list = () => new Promise<LiveSessionView[]>((resolve) => (answer = resolve));
    const { app, host } = await setup({ list });
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    const nothing = dialog.getByText(/No open sessions/u);
    await expect.element(dialog.getByText("Checking for kept terminals…")).toBeVisible();
    await expect.element(dialog.getByRole("button", { name: "Delete host" })).toBeDisabled();
    expect(nothing.elements()).toHaveLength(0);
    answer([keptOn(host.id, "a"), keptOn("another", "b")]);
    const open = dialog.getByRole("list", { name: "Open on work" });
    await expect.element(open.getByText("1 session", { exact: true })).toBeVisible();
    await expect.element(open.getByText("Kept terminal", { exact: true })).toBeVisible();
    await expect.element(dialog.getByText(/Terminals kept on work are ended after/u)).toBeVisible();
    await expect.element(dialog.getByRole("button", { name: "Delete host" })).toBeEnabled();
    expect(nothing.elements()).toHaveLength(0);
  });

  it("says when the kept terminals could not be checked, and still deletes", async () => {
    const { app, host } = await setup({ list: () => Promise.reject(new Error("no answer")) });
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await expect
      .element(dialog.getByText(/Could not check for terminals kept on work: no answer\./u))
      .toBeVisible();
    await expect.element(dialog.getByText(/still ends them if it can be reached/u)).toBeVisible();
    expect(dialog.getByText(/No open sessions/u).elements()).toHaveLength(0);
    await dialog.getByRole("button", { name: "Delete host" }).click();
    await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
  });

  it("counts a kept terminal with a tab once, and not at all once that tab closed", async () => {
    let listed: LiveSessionView[] = [];
    const { app, host, events } = await setup({
      address: "reconnect.test",
      list: async () => listed,
    });
    app.tabs.connectHost(host);
    const tab = app.workspace.activeTab!;
    const paneId = paneIds(tab.root)[0]!;
    await waitFor(() => expect(app.workspace.terminal(paneId)?.getStatus().kind).toBe("running"));
    events[0]!.onAnswered!();
    listed = [keptOn(host.id, app.workspace.terminal(paneId)!.keptSession!)];
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await expect.element(dialog.getByRole("button", { name: "Delete host" })).toBeEnabled();
    await expect.element(dialog.getByText("1 session", { exact: true })).toBeVisible();
    expect(dialog.getByText(/Kept terminal/u).elements()).toHaveLength(0);
    app.workspace.closeTab(tab.id);
    await expect.element(dialog.getByText(/No open sessions/u)).toBeVisible();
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
    expect(made.app.hostActions.hostImpact(made.host.id, ...NOTHING_READ).sessions).toHaveLength(1),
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
