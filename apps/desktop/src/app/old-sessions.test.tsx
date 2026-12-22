// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// A tab saved by a version that attached tmux and Herdr sessions: its pane says
// where the session was, opens nothing by itself, and is saved back as it was read.

import { afterEach, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import type { PaneLaunchSpec, SessionClient } from "@/ipc/index.ts";
import "@/app/styles.css";

let app: Workbench | undefined;
afterEach(() => app?.dispose());

const key = { runtimeId: "$3", witness: 1_700_000_005 };

/** Restores a split of a local shell and the old session, saved on the host "web-1". */
async function restored(session: Omit<Extract<PaneLaunchSpec, { kind: "session" }>, "hostId">) {
  const hosts = fakeHosts();
  const hostId = (await hosts.saveHost({ label: "web-1", address: "reconnect.test" })).hosts[0]!.id;
  const launch: PaneLaunchSpec = { ...session, hostId };
  const store = fakeWorkspace();
  const tab = {
    id: "old",
    title: "Release",
    hostId: null,
    projectId: "home",
    kind: "terminal" as const,
    tree: {
      kind: "split" as const,
      direction: "row" as const,
      sizes: [30, 70],
      focusedChild: 1,
      children: [
        { kind: "pane" as const, launch: { kind: "local" as const }, name: "Shell" },
        { kind: "pane" as const, launch, name: "Build" },
      ],
    },
  };
  await store.save({ activeTab: "old", tabs: [tab] });
  const open = vi.fn<SessionClient["open"]>((...args) => fakeSessions.open(...args));
  app = new Workbench({
    sessions: { ...fakeSessions, open },
    hosts,
    vault: fakeVault(),
    settings: fakeSettings(),
    storage: undefined,
    root: document.documentElement,
    userAgent: "test",
    clipboard: undefined,
  });
  await app.savedWorkspaces.restoreWorkspace(store);
  const view = await render(<Root shell={app} />);
  const [shell, old] = paneIds(app.workspace.activeTab!.root);
  await vi.waitFor(() => expect(app!.workspace.terminal(shell!)?.getStatus().kind).toBe("running"));
  return { app, view, store, open, hostId, tab, shell: shell!, old: old! };
}

it.each([
  { name: "tmux", session: { kind: "session", instance: "tmux:4242:1700000000", ...key } },
  { name: "Herdr", session: { kind: "session", instance: "herdr:core", ...key } },
  {
    name: "tmux",
    session: {
      kind: "session",
      instance: "tmux:4242:1700000000",
      ...key,
      detached: true,
      conversation: { cli: "codex", id: "original-thread", hostId: "web" },
    },
  },
] as const)("shows an old $name session beside its sibling, and saves it back", async (old) => {
  const { app: shell, view, store, open, hostId, tab, ...panes } = await restored(old.session);
  const section = view.container.querySelector(`section[data-pane-id="${panes.old}"]`)!;
  await vi.waitFor(() =>
    expect(section.textContent).toContain(
      `This pane showed a ${old.name} session on web-1. Tauminus no longer attaches to it, but it may still be running there. Open a terminal on the host to attach to it.`,
    ),
  );
  // A note, not a failed connection: nothing to try again and nothing to resume.
  expect(section.querySelector('[role="alert"]')).toBeNull();
  await expect
    .element(view.getByRole("button", { name: /Try again|Resume/u }))
    .not.toBeInTheDocument();
  // Only the sibling opened a session.
  expect(
    open.mock.calls.map(([spec]) => spec.kind).filter((kind) => kind !== "unavailable"),
  ).toEqual(["local"]);
  expect(shell.workspace.activeTab?.focused).toBe(panes.old);
  expect(shell.workspace.paneName(panes.old)).toBe("Build");

  // A change to the tab saves it, with the old session as it was read.
  shell.workspace.renameTab(shell.workspace.activeTab!.id, "Renamed");
  await vi.waitFor(() => expect(store.saved?.tabs[0]?.title).toBe("Renamed"));
  expect(store.saved?.tabs[0]?.tree).toEqual(tab.tree);

  await view.getByRole("button", { name: "New terminal", exact: true }).click();
  await vi.waitFor(() =>
    expect(open.mock.calls.at(-1)?.[0]).toMatchObject({ kind: "host", hostId }),
  );
  await vi.waitFor(() => expect(shell.activeController()?.getStatus().kind).toBe("running"));
});

it("closes and quits without saying that anything is kept", async () => {
  const { app: shell, view } = await restored({
    kind: "session",
    instance: "tmux:4242:1700000000",
    ...key,
  });
  await view
    .getByRole("tablist", { name: "Terminal tabs" })
    .getByRole("button", { name: "Close Release" })
    .click();
  const dialog = page.getByRole("dialog", { name: "Close Release?" });
  await expect.element(dialog).toBeVisible();
  expect(dialog.element().textContent).not.toMatch(/tmux|herdr|detach|reattach|keep/iu);
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect.element(dialog).not.toBeInTheDocument();
  shell.windowLifecycle.openQuitDialog();
  const quit = page.getByRole("dialog", { name: /^Quit/u });
  await expect.element(quit.getByText("1 local terminal and agent tab")).toBeVisible();
  expect(quit.element().textContent).not.toMatch(/tmux|herdr|detach|reattach/iu);
});
