// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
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
import { fakeRuntimeClient, fakeRuntimeControls } from "@/ipc/fake-runtime.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { FilesClient } from "@/ipc/files.ts";
import type { ForwardState, HostsClient, SessionKeyView } from "@/ipc/index.ts";
import "@/app/styles.css";

const PATIENT = { timeout: 5000 };
const waitFor = (check: () => unknown) => vi.waitFor(check, PATIENT);

const shells: Workbench[] = [];
beforeEach(() => fakeRuntimeControls.reset());
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

const keyOf = (host: string, id: string): SessionKeyView => ({
  instance: fakeRuntimeControls.instance(host),
  runtimeId: id,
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
    runtime: fakeRuntimeClient,
    hosts: saved,
    vault: fakeVault(),
    files: watched,
    forwards: {
      ...fakeForwards(() => "ok"),
      status: async () => (options.tunnel ? [listening(workId, "pg")] : []),
    },
    defaultRuntime: () => "plain",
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
      await dialog.getByRole("button", { name: "End them" }).click();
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
      .element(dialog.getByRole("button", { name: "End them" }))
      .toHaveClass(/tm-btn-danger/u);
  });

  it("offers Detach, and says a plain SSH session's remote process is unverified", async () => {
    const { app, host } = await setup();
    app.tabs.connectHost(host);
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await expect.element(dialog.getByRole("button", { name: "Detach", exact: true })).toBeVisible();
    expect(dialog.getByRole("button", { name: /keep running/u }).elements()).toHaveLength(0);
    await expect.element(dialog.getByText(/remote process is unverified/u)).toBeVisible();
  });

  it.each(["Detach and keep running", "End them"])(
    "%s affects only the listed Herdr sessions",
    async (choice) => {
      const { app, host } = await setup();
      const sessions = [
        { id: "t1", name: "build", space: "s1", witness: 1_700_000_000_123 },
        { id: "t2", name: "deploy", space: "s1", witness: 1_700_000_000_456 },
      ];
      fakeRuntimeControls.herdr(host.id, [
        ...sessions,
        { id: "t3", name: "unattached", witness: 1_700_000_000_789 },
      ]);
      for (const session of sessions) {
        expect(
          app.tabs.attachRuntimeSession(
            host.id,
            { instance: "herdr:core", runtimeId: session.id },
            session.witness,
            HOME_TERMINAL,
            { session: session.name, space: session.space },
          ).ok,
        ).toBe(true);
        // oxlint-disable-next-line no-await-in-loop -- each tab must mount its PTY before the next opens
        await waitFor(() =>
          expect(fakeRuntimeControls.commands()).toContain(`herdr attach ${session.id}`),
        );
      }
      await waitFor(() =>
        expect(
          app.hostActions.hostImpact(host.id, { kind: "ready", transfers: [] }).sessions,
        ).toEqual(["build", "deploy"]),
      );
      app.hostActions.askDeleteHost(host.id);
      const dialog = question();
      const row = dialog.getByRole("listitem").filter({ hasText: "2 sessions" });
      await expect.element(row.getByText("build, deploy")).toBeVisible();
      const before = fakeRuntimeControls.commands().length;
      await dialog.getByRole("button", { name: choice }).click();
      await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
      const ended = choice === "End them";
      expect(fakeRuntimeControls.commands().slice(before)).toEqual(
        ended ? ["end t1", "end t2"] : [],
      );
      expect(fakeRuntimeControls.herdrTerminals(host.id)).toEqual(
        ended ? ["t3"] : ["t1", "t2", "t3"],
      );
    },
  );

  it("deletes with one button when nothing is open on the host", async () => {
    const { app, host } = await setup();
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await expect
      .element(dialog.getByText(/No open sessions, tabs, tunnels or transfers/u))
      .toBeVisible();
    expect(dialog.getByRole("button", { name: "End them" }).elements()).toHaveLength(0);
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

/** A host with one attached tmux session, and the dialog's clients. */
async function withTmux(session = "$1", witness = 1_700_000_101) {
  const made = await setup();
  const key = keyOf(made.host.id, session);
  expect(made.app.tabs.attachRuntimeSession(made.host.id, key, witness).ok).toBe(true);
  await waitFor(() =>
    expect(fakeRuntimeControls.commands().some((c) => c.startsWith("attach"))).toBe(true),
  );
  return made;
}

describe("detach and end", () => {
  it("Detach closes the host's tabs and leaves its tmux sessions running", async () => {
    const { app, host, touched } = await withTmux();
    const others = app.workspace.getSnapshot().tabs.length;
    const sent = fakeRuntimeControls.commands().length;
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await expect
      .element(dialog.getByRole("button", { name: "Detach and keep running" }))
      .toBeVisible();
    await expect.element(dialog.getByText(/Detach keeps the tmux sessions running/u)).toBeVisible();
    await dialog.getByRole("button", { name: "Detach and keep running" }).click();
    await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
    // Closing the tabs only lets go of the sessions: nothing was sent to end
    // or change anything on the host.
    const after = fakeRuntimeControls.commands().slice(sent);
    expect(after.filter((command) => !command.startsWith("detach"))).toEqual([]);
    expect(touched).toEqual([]);
    expect(fakeRuntimeControls.sessions(host.id).some((s) => s.id === "$1")).toBe(true);
    expect(app.workspace.getSnapshot().tabs.length).toBeLessThan(others);
  });

  it("End them ends each session on the host, then deletes it", async () => {
    const { app, host, touched } = await withTmux();
    const sent = fakeRuntimeControls.commands().length;
    app.hostActions.askDeleteHost(host.id);
    await question().getByRole("button", { name: "End them" }).click();
    await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
    // The one thing sent to the host is the end of the session it listed.
    const after = fakeRuntimeControls.commands().slice(sent);
    expect(after.filter((command) => !command.startsWith("detach"))).toEqual(["end $1"]);
    expect(fakeRuntimeControls.sessions(host.id).some((s) => s.id === "$1")).toBe(false);
    // Nothing else ran on the host: no file was written or removed.
    expect(touched).toEqual([]);
  });

  it("counts and ends a session once, however many windows it shows", async () => {
    // The fake host's first session has two windows: two panes in one tab.
    const { app, host } = await withTmux("$0", 1_700_000_100);
    await waitFor(() =>
      expect(
        app.hostActions.hostImpact(host.id, { kind: "ready", transfers: [] }).sessions,
      ).toHaveLength(1),
    );
    const tab = app.workspace.getSnapshot().tabs.find((t) => app.tabs.tabPlace(t).host === host.id);
    await waitFor(() => expect(tab && paneIds(tab.root).length).toBe(2));
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await expect.element(dialog.getByText(/^1 session/u)).toBeVisible();
    const sent = fakeRuntimeControls.commands().length;
    await dialog.getByRole("button", { name: "End them" }).click();
    await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
    const after = fakeRuntimeControls.commands().slice(sent);
    expect(after.filter((command) => command.startsWith("end"))).toEqual(["end $0"]);
  });

  it("keeps the host and its tabs, and says why, when a session cannot be ended", async () => {
    const { app, host } = await withTmux();
    const tabs = app.workspace.getSnapshot().tabs.length;
    fakeRuntimeControls.failNextEnd({ code: "unavailable", message: "no route" });
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await dialog.getByRole("button", { name: "End them" }).click();
    await expect.element(dialog.getByRole("alert")).toMatchTextContent(/the host is kept/u);
    expect(savedLabels(app)).toContain("work");
    expect(app.workspace.getSnapshot().tabs).toHaveLength(tabs);
    // The question stays, so Detach is still there.
    await expect
      .element(dialog.getByRole("button", { name: "Detach and keep running" }))
      .toBeEnabled();
  });

  it("keeps the host's tabs when the delete fails and the host stays", async () => {
    const { app, host, hosts } = await withTmux();
    const tabs = app.workspace.getSnapshot().tabs.length;
    hosts.failNextDelete("the host list could not be saved");
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await dialog.getByRole("button", { name: "Detach and keep running" }).click();
    await expect
      .element(dialog.getByRole("alert"))
      .toMatchTextContent(/the host list could not be saved/u);
    expect(savedLabels(app)).toContain("work");
    expect(app.workspace.getSnapshot().tabs).toHaveLength(tabs);
    // Asked again, it deletes.
    await dialog.getByRole("button", { name: "Detach and keep running" }).click();
    await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
    expect(app.workspace.getSnapshot().tabs.length).toBeLessThan(tabs);
  });

  it("keeps the host when ending a session needs a sign-in that was not given", async () => {
    const { app, host } = await withTmux();
    const tabs = app.workspace.getSnapshot().tabs.length;
    fakeRuntimeControls.failNextEnd({ code: "cancelled", message: "cancelled" });
    app.hostActions.askDeleteHost(host.id);
    const dialog = question();
    await dialog.getByRole("button", { name: "End them" }).click();
    await expect
      .element(dialog.getByRole("alert"))
      .toMatchTextContent(/sign in to end it; the host is kept/u);
    expect(savedLabels(app)).toContain("work");
    expect(app.workspace.getSnapshot().tabs).toHaveLength(tabs);
  });

  it("shows Home once the host that was shown is gone", async () => {
    const { app, host } = await withTmux();
    expect(app.tabs.tabPlace(app.workspace.activeTab!).host).toBe(host.id);
    app.hostActions.askDeleteHost(host.id);
    await question().getByRole("button", { name: "Detach and keep running" }).click();
    await waitFor(() => expect(savedLabels(app)).toEqual(["other"]));
    const { pickedProject, pickedHost } = app.getState();
    expect(pickedHost).toBeUndefined();
    expect(pickedProject === undefined || pickedProject === HOME_PROJECT).toBe(true);
    expect(app.workspace.getSnapshot().tabs.some((tab) => tab.host === host.id)).toBe(false);
  });
});
