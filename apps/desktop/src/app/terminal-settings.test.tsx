// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable no-await-in-loop -- each terminal is checked in turn */

import "@/app/styles.css";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { type Locator, page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Root } from "@/app/Root.tsx";
import {
  connectedLink,
  connectingLink,
  needsUpdateLink,
  reconnectingLink,
  stateUnavailableLink,
  unreachableLink,
} from "@/features/hosts/test-support.ts";
import { Workbench } from "@/app/workbench.ts";
import {
  choose,
  expectPicked,
  optionValues,
  picker,
  pickedValue,
} from "@/design/select-testing.ts";
import { observedAt } from "@/features/hosts/host-status.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { fakeSessions, fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { fakeForwards } from "@/ipc/fake-forwards.ts";
import { FakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeSessionInventory } from "@/ipc/fake-inventory.ts";
import { fakeInventory, fakePreflight } from "@/ipc/fake-preflight.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { createFakeAgentSession } from "@/ipc/fake-runtime.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type {
  HostLinkClient,
  LinkView,
  SessionClient,
  SessionInventoryClient,
  SessionInventoryView,
  SettingsClient,
} from "@/ipc/index.ts";

const apps: Workbench[] = [];
beforeEach(() => fakeInventory.reset());
afterEach(() => {
  for (const app of apps.splice(0)) app.dispose();
});

interface Started {
  app: Workbench;
  web: string;
  db: string;
  settings: SettingsClient;
  hosts: ReturnType<typeof fakeHosts>;
}

async function openHostActions(dialog: Locator) {
  await dialog.getByRole("button", { name: "Host actions", exact: true }).click();
}
async function hostAction(dialog: Locator, name: string) {
  await openHostActions(dialog);
  await page.getByRole("menuitem", { name, exact: true }).click();
}

/** Two saved hosts, web and db, and the settings the test seeded. */
async function start(
  seed: (settings: SettingsClient, hosts: Record<string, string>) => Promise<void>,
  clients: Pick<
    ConstructorParameters<typeof Workbench>[0],
    "agents" | "files" | "forwards" | "hostLinks" | "inventory"
  > & {
    sessions?: SessionClient;
  } = {},
) {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "web", address: "web.test", tags: [] });
  await hosts.saveHost({ label: "db", address: "db.test", tags: [] });
  const ids = Object.fromEntries((await hosts.list()).hosts.map((h) => [h.label, h.id]));
  const settings = fakeSettings();
  await seed(settings, ids);
  const projects = fakeProjects({
    home: "/home/me",
    folders: [
      { host: null, path: "/home/me" },
      { host: ids["web"]!, path: "/api" },
    ],
    hosts: () => Object.values(ids),
    windowsHosts: [],
  });
  const app = new Workbench({
    sessions: fakeSessionsOver(projects),
    ...clients,
    projects,
    hosts,
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
    settings,
    preflight: fakePreflight(),
  });
  apps.push(app);
  await app.settings.load();
  await app.hosts.load();
  await app.projects.load();
  await render(
    <div style={{ height: 600 }}>
      <Root shell={app} />
    </div>,
  );
  const started: Started = { app, web: ids["web"] ?? "", db: ids["db"] ?? "", settings, hosts };
  return started;
}

/** Every terminal of the workspace, with the host it runs on (`null` for This computer). */
function terminals(app: Workbench): { host: string | null; controller: TerminalController }[] {
  const out: { host: string | null; controller: TerminalController }[] = [];
  app.workspace.forEachTerminal((controller) => {
    const spec = controller.spec;
    out.push({ host: spec.kind === "host" ? spec.hostId : null, controller });
  });
  return out;
}

/** A session scan at `scannedMs` with tmux running and Herdr in state `herdr`. */
function scanOf(scannedMs: number | null, herdr: string): SessionInventoryView {
  return {
    scanning: false,
    scannedMs,
    runtimes: [
      { kind: "herdr", state: herdr, version: null, reason: null },
      { kind: "tmux", state: "running", version: "3.4", reason: null },
    ],
    sessions: [],
    skipped: 0,
    unassigned: null,
    new: 0,
    failure: null,
    spaces: [],
  };
}

/** A host link client whose values a test sends to every subscriber of a host. */
function linkHub() {
  const listeners = new Map<string, Set<(link: LinkView) => void>>();
  const client: HostLinkClient = {
    subscribe: (id, listener) => {
      const set = listeners.get(id) ?? new Set();
      listeners.set(id, set.add(listener));
      listener(connectingLink());
      return () => set.delete(listener);
    },
    reconnect: async () => {},
    cancel: async () => {},
    disable: async () => {},
  };
  const emit = (id: string, link: LinkView) => {
    for (const listener of listeners.get(id) ?? []) listener(link);
  };
  return { client, emit };
}

/** Today at `hours:minutes`, local time, so the page prints it as `HH:MM`. */
function todayAt(hours: number, minutes: number): number {
  const now = new Date();
  return new Date(now.getFullYear(), now.getMonth(), now.getDate(), hours, minutes).getTime();
}

/** Opens the Host tools filters (tag and favourites), unless they are open. */
async function openFilter(dialog: Locator) {
  const button = dialog.getByRole("button", { name: "Filter hosts" });
  await expect.element(button).toBeVisible();
  if (button.element().getAttribute("aria-expanded") !== "true") await button.click();
}

/** Waits for the Hosts page's Connection, Runtime and Freshness to read these. */
function statusAxes(dialog: ReturnType<typeof page.getByRole>) {
  return async (connection: string, runtime: string, freshness: string) => {
    await expect.element(dialog.getByText(runtime, { exact: true })).toBeVisible();
    // The Status list, wherever the page places it beside the host's details.
    const status = dialog.element().querySelector('dl[aria-label="Status"]');
    const shown = [...(status?.querySelectorAll("dd") ?? [])].map((dd) => dd.textContent);
    expect(shown.slice(0, 3)).toEqual([connection, runtime, freshness]);
  };
}

const hostOf = (app: Workbench, label: string) => {
  const host = app.hosts.getSnapshot().view.hosts.find((h) => h.label === label);
  if (!host) throw new Error(label);
  return host;
};

const ring = (controller: TerminalController) =>
  new Promise<void>((resolve) => controller.terminal.write("\u0007", resolve));

describe("Terminal settings per host", () => {
  it("a host override of bell or scrollback affects only that host's terminals", async () => {
    const { app, web } = await start(async (settings, ids) => {
      await settings.override(ids["web"] ?? "", "terminal.scrollback", 2_000);
      await settings.override(ids["web"] ?? "", "terminal.bell", "off");
    });
    app.tabs.connectHost(hostOf(app, "web"));
    app.tabs.connectHost(hostOf(app, "db"));
    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    const all = terminals(app);
    expect(all).toHaveLength(3);
    for (const { host, controller } of all) {
      const mine = host === web;
      expect(controller.terminal.options.scrollback).toBe(mine ? 2_000 : 10_000);
      controller.setWatched(false);
      await ring(controller);
      // The web terminal ignores the bell; the others show it.
      expect(controller.getActivity()).toBe(mine ? "idle" : "waiting");
    }
  });

  it("applies a host's new override to its open terminals when it is instant, and not the scrollback", async () => {
    const { app, web, settings } = await start(async () => {});
    app.tabs.connectHost(hostOf(app, "web"));
    // Its session has begun before the settings change: that is an existing tab.
    await vi.waitFor(() =>
      expect(terminals(app)[0]?.controller.getStatus().kind).not.toBe("starting"),
    );
    app.tabs.connectHost(hostOf(app, "db"));
    const [first] = terminals(app);
    if (!first) throw new Error("no terminal");
    first.controller.setWatched(false);
    app.settings.take(await settings.override(web, "terminal.bell", "off"), web);
    app.settings.take(await settings.override(web, "terminal.scrollback", 4_000), web);
    await ring(first.controller);
    const web1 = terminals(app).find((t) => t.host === web);
    const db1 = terminals(app).find((t) => t.host !== web);
    if (!web1 || !db1) throw new Error("terminals");
    web1.controller.setWatched(false);
    db1.controller.setWatched(false);
    await ring(web1.controller);
    await ring(db1.controller);
    expect(web1.controller.getActivity()).toBe("idle");
    expect(db1.controller.getActivity()).toBe("waiting");
    // The scrollback of a terminal that began is not touched.
    expect(web1.controller.terminal.options.scrollback).toBe(10_000);
    // A terminal opened now takes it.
    app.tabs.connectHost(hostOf(app, "web"));
    const later = terminals(app).findLast((t) => t.host === web);
    expect(later?.controller.terminal.options.scrollback).toBe(4_000);
  });
});

async function applyAndReopenConnections(app: Workbench, dialog: Locator) {
  await dialog.getByRole("button", { name: "Apply" }).click();
  await expect.element(dialog.getByText(/^Applied 1 setting\./u)).toBeVisible();
  await userEvent.keyboard("{Escape}");
  await expect.element(dialog).not.toBeInTheDocument();
  app.settings.open({ group: "connections" });
  await page.getByText("Connection options", { exact: true }).click();
}

describe("Terminal settings in the dialog", () => {
  it.each(["stepper", "shortcut", "direct"])(
    "orders overlapping zoom writes starting with %s",
    async (first) => {
      const { app, settings } = await start(async () => {});
      const write = settings.set.bind(settings);
      let release!: () => void;
      const waiting = new Promise<void>((resolve) => {
        release = resolve;
      });
      const set = vi.spyOn(settings, "set").mockImplementationOnce(async (...args) => {
        await waiting;
        return write(...args);
      });
      app.settings.open({ group: "appearance" });
      const button = page.getByRole("button", { name: "Increase Application zoom" });
      const field = page.getByRole("spinbutton", { name: "Application zoom" });
      await expect.element(field).toHaveValue(100);
      try {
        if (first === "shortcut") void app.settings.zoomApplication(1);
        else if (first === "direct") {
          await field.fill("150");
          await userEvent.keyboard("{Enter}");
        } else await button.click();
        await vi.waitFor(() =>
          expect(set).toHaveBeenCalledWith("appearance.zoom", first === "direct" ? 150 : 110),
        );
        if (first === "shortcut") await button.click();
        else void app.settings.zoomApplication(1);
      } finally {
        release();
      }
      await expect.element(field).toHaveValue(first === "direct" ? 160 : 120);
    },
  );

  it("refreshes synced App preferences without dropping a pending edit", async () => {
    const { app, settings } = await start(async () => {});
    app.settings.open({ group: "terminal" });
    await page.getByText("Appearance and behavior", { exact: true }).click();
    const scrollback = page.getByRole("textbox", { name: "Scrollback lines" });
    await scrollback.fill("3000");
    app.settings.take(await settings.set("terminal.size", 18));
    await expect
      .element(page.getByRole("spinbutton", { name: "Size", exact: true }))
      .toHaveValue(18);
    await expect.element(scrollback).toHaveValue("3000");
    await expect.element(page.getByRole("button", { name: "Apply", exact: true })).toBeEnabled();
  });

  it("applies scrollback to new sessions after Apply and leaves existing tabs unchanged", async () => {
    const { app } = await start(async () => {});
    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    const before = terminals(app);
    expect(before[0]?.controller.terminal.options.scrollback).toBe(10_000);
    app.settings.open({ group: "terminal" });
    await page.getByText("Appearance and behavior", { exact: true }).click();
    const field = page.getByRole("textbox", { name: "Scrollback lines" });
    await field.fill("3000");
    // Typed but not applied: no terminal changes.
    expect(before[0]?.controller.terminal.options.scrollback).toBe(10_000);
    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    expect(terminals(app).at(-1)?.controller.terminal.options.scrollback).toBe(10_000);
    await page.getByRole("button", { name: "Apply" }).click();
    await vi.waitFor(() =>
      expect(app.settings.terminalFeed(null).current().scrollback).toBe(3_000),
    );
    expect(before[0]?.controller.terminal.options.scrollback).toBe(10_000);
    expect(terminals(app).at(1)?.controller.terminal.options.scrollback).toBe(10_000);
    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    expect(terminals(app).at(-1)?.controller.terminal.options.scrollback).toBe(3_000);
  });

  it("keeps the live terminal and preview on the same accepted typography", async () => {
    const { app } = await start(async () => {});
    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    const terminal = terminals(app)[0]?.controller;
    app.settings.open({ group: "terminal" });
    const sample = page.getByRole("figure", { name: /Terminal preview/ });
    await expect.element(sample).toBeVisible();
    const previewRows = sample.element().querySelector<HTMLElement>(".xterm-rows")!;
    for (const [label, input, option, expected] of [
      ["Size", "18", "fontSize", 18],
      ["Line height", "135", "lineHeight", 1.35],
      ["Font weight", "500", "fontWeight", 500],
      ["Character spacing", "2", "letterSpacing", 2],
    ] as const) {
      await page.getByRole("spinbutton", { name: label, exact: true }).fill(input);
      await userEvent.keyboard("{Enter}");
      await vi.waitFor(() => expect(terminal?.terminal.options[option]).toBe(expected));
    }
    await expect.poll(() => getComputedStyle(previewRows).fontSize).toBe("18px");
    await expect
      .poll(() => getComputedStyle(previewRows.querySelector("span:not(.xterm-bold)")!).fontWeight)
      .toBe("500");
    expect(previewRows.isConnected).toBe(true);
  });

  it("toasts that existing tabs are unchanged when the default shell changes", async () => {
    const { app } = await start(async () => {});
    await fakePreflight().run(null);
    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    app.settings.open({ group: "terminal" });
    await page.getByRole("button", { name: "Default shell", exact: true }).click();
    await page.getByRole("option", { name: /fish/ }).click();
    await expect
      .element(
        page.getByText("New terminals on This computer use fish. Existing tabs are unchanged."),
      )
      .toBeVisible();
  });

  it("saves and clears the named default identity across Settings reopens (#875)", async () => {
    const { app } = await start(async () => {});
    await app.vault.create("fixture password");
    const id = await app.vault.saveIdentity({
      name: "Release key",
      user: "deploy",
      generate: "ed25519",
    });
    const other = await app.vault.saveIdentity({
      name: "Release  key",
      user: "backup",
      generate: "ed25519",
    });
    const clearLookalikes = [];
    for (const name of ["No  default identity", "No\u00a0default identity"]) {
      const key = await app.vault.saveIdentity({ name, user: "ops", generate: "ed25519" });
      clearLookalikes.push({ name, key });
    }
    await app.vault.saveIdentity({
      name: "Saved\u00a0identity unavailable",
    });
    const nonbreaking = await app.vault.saveIdentity({ name: "Release\u00a0key" });
    const invisible = await app.vault.saveIdentity({ name: "Release key\u200b" });
    const dialog = page.getByRole("dialog", { name: "Settings" });
    const identity = dialog.getByRole("button", { name: "Identity", exact: true });
    app.settings.open({ group: "connections" });
    await page.getByText("Connection options", { exact: true }).click();
    await expect.element(identity).toHaveTextContent("No default identity");
    await identity.click();
    await expect.element(page.getByRole("listbox")).toBeVisible();
    const labels = page
      .getByRole("option")
      .elements()
      .filter((option) => option instanceof HTMLElement)
      .map((option) => option.innerText.replaceAll("\u00a0", " ").replaceAll("\u200b", ""));
    expect(labels.filter((label) => label === "No default identity")).toHaveLength(1);
    expect(labels).toContain(`Vault · Release key [${nonbreaking}]`);
    expect(labels).toContain(`Vault · Release key [${invisible}]`);
    expect(labels).toContain("Vault · Saved identity unavailable");
    await expect
      .element(
        page.getByRole("option", { name: `Vault · Release key [backup, ${other}]`, exact: true }),
      )
      .toBeVisible();
    const keyLabel = `Vault · Release key [deploy, ${id}]`;
    await page.getByRole("option", { name: keyLabel, exact: true }).click();
    await applyAndReopenConnections(app, dialog);
    await expect.element(identity).toHaveTextContent(keyLabel);
    await expect.element(identity).toHaveAccessibleDescription(/Release key/);
    await expect.element(identity).toHaveAttribute("data-value", id);

    for (const { name, key } of clearLookalikes) {
      const label = `Vault · No default identity [ops, ${key}]`;
      await identity.click();
      await page.getByRole("option", { name: label, exact: true }).click();
      await applyAndReopenConnections(app, dialog);
      await expect.element(identity).toHaveAttribute("data-value", key);
      await expect.element(identity).toHaveTextContent(label);
      expect(app.vault.getSnapshot().identities.find((item) => item.id === key)?.name).toBe(name);
    }

    await identity.click();
    await expect
      .element(page.getByRole("option", { name: "No default identity", exact: true }))
      .toBeVisible();
    await userEvent.keyboard("{Home}{Enter}");
    await applyAndReopenConnections(app, dialog);
    await expect.element(identity).toHaveTextContent("No default identity");
    await expect.element(identity).toHaveAttribute("data-value", "");
  });

  it.each(["No default identity", "Saved identity unavailable"])(
    "distinguishes a saved identity named '%s' with a zero-width space (#883)",
    async (reserved) => {
      const { app, settings } = await start(async (client) => {
        await client.set("connections.identity", "missing-key");
      });
      await app.vault.create("fixture password");
      const name = `${reserved}\u200b`;
      const id = await app.vault.saveIdentity({ name, generate: "ed25519" });
      const dialog = page.getByRole("dialog", { name: "Settings" });
      const identity = dialog.getByRole("button", { name: "Identity", exact: true });
      const savedReference = async () =>
        (await settings.list()).find((view) => view.id === "connections.identity")?.value.text;

      app.settings.open({ group: "connections" });
      await page.getByText("Connection options", { exact: true }).click();
      await expect.element(identity).toHaveTextContent("Saved identity unavailable");
      await expectPicked(identity, "missing-key");
      await identity.click();
      await userEvent.keyboard(`${reserved.charAt(0)}{Enter}`);
      await expectPicked(identity, id);
      await applyAndReopenConnections(app, dialog);
      expect(await savedReference()).toBe(id);
      const label = `Vault · ${reserved}`;
      await expectPicked(identity, id);
      await expect.element(identity.getByText(label)).toBeVisible();
      await expect.element(identity).toHaveAccessibleDescription(new RegExp(label, "u"));
      await identity.click();
      const option = page.getByRole("option", { name: label });
      await expect.element(option).toBeVisible();
      await expect.element(option).toHaveAttribute("aria-selected", "true");
      await userEvent.keyboard("{Home}{Enter}");
      await applyAndReopenConnections(app, dialog);
      await expect.element(identity).toHaveTextContent("No default identity");
      await expectPicked(identity, "");
      expect(await savedReference()).toBe("");
      expect(app.vault.getSnapshot().identities.find((item) => item.id === id)?.name).toBe(name);
    },
  );

  it("preserves locked and missing identities in App and Host scope", async () => {
    const { app, web, settings } = await start(async () => {});
    await app.vault.create("fixture password");
    const id = await app.vault.saveIdentity({ name: "Release key", generate: "ed25519" });
    await settings.set("connections.identity", id);
    await settings.override(web, "connections.identity", "missing-key");
    await app.vault.lock();

    app.settings.open({ group: "connections" });
    await page.getByText("Connection options", { exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Settings" });
    const identity = dialog.getByRole("button", { name: "Identity", exact: true });
    await expect.element(identity).toHaveTextContent("Saved identity unavailable");
    await expect.element(identity).toHaveAccessibleDescription(/Saved identity unavailable/);
    await dialog.getByRole("textbox", { name: "Connect timeout" }).fill("60");
    await dialog.getByRole("button", { name: "Apply" }).click();
    await expect.element(dialog.getByText(/^Applied 1 setting\./u)).toBeVisible();
    await app.vault.unlock("fixture password");
    await expect.element(identity).toHaveTextContent("Vault · Release key");
    await expect.element(identity).toHaveAttribute("data-value", id);

    app.settings.open({ group: "connections", host: web });
    await dialog.getByText("Connection options", { exact: true }).click();
    await expect.element(identity).toHaveTextContent("Saved identity unavailable");
    await expect.element(identity).toHaveAttribute("data-value", "missing-key");
    await identity.click();
    await page.getByRole("option", { name: "No default identity" }).click();
    await dialog.getByRole("button", { name: "Apply" }).click();
    await expect.element(dialog.getByText(/^Applied 1 setting\./u)).toBeVisible();
    await expect.element(identity).toHaveTextContent("No default identity");
    await dialog.getByRole("button", { name: "Use app value" }).click();
    await expect.element(identity).toBeEnabled();
    await expect.element(identity).toHaveTextContent("Vault · Release key");
    await expect.element(identity).toHaveAccessibleDescription(/Release key.*Inherited from App/);
  });

  it("opens the host's editor from Open in Host tools and closes Settings", async () => {
    const { app, web } = await start(async () => {});
    app.settings.open({ group: "connections", host: web });
    await page.getByRole("button", { name: "Open in Host tools" }).click();
    const tools = page.getByRole("dialog", { name: "Host tools" });
    await expect.element(tools).toBeVisible();
    await expect.element(tools.getByRole("heading", { name: "Edit web" })).toBeVisible();
    expect(page.getByRole("dialog").elements()).toHaveLength(1);
    expect(app.settings.controller.request).toBeUndefined();
    expect(page.getByRole("dialog", { name: "Settings" }).elements()).toHaveLength(0);
  });

  it("shows the host's connection with its reason and survival in Host tools", async () => {
    const links = linkHub();
    const { app, web } = await start(async () => {}, { hostLinks: links.client });
    const retryAt = todayAt(23, 59);
    app.hostActions.openHostTools(web);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    links.emit(web, reconnectingLink(3, retryAt));
    await statusAxes(dialog)(
      `Reconnecting, attempt 3, next try ${observedAt(retryAt, Date.now())}: The SSH link stopped answering`,
      "Not checked yet",
      "Not read yet",
    );
    // What a run survives sits on the Connection row, as a tip the keyboard reaches.
    await expect
      .element(
        dialog.getByRole("button", {
          name: "Survives logout: Unknown. Survives reboot: Unknown.",
        }),
      )
      .toBeVisible();
    expect(dialog.getByText("Survives logout", { exact: true }).elements()).toHaveLength(0);
  });

  it("offers Open updates in Host tools for a connected host whose runtime needs an update", async () => {
    const links = linkHub();
    const { app, web } = await start(async () => {}, { hostLinks: links.client });
    app.hostActions.openHostTools(web);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    const update = dialog.getByRole("button", { name: "Open updates" });
    links.emit(web, connectedLink(["tmux"], todayAt(14, 32)));
    await statusAxes(dialog)("Connected", "Running tmux", "Live, read at 14:32");
    expect(update.elements()).toHaveLength(0);
    // The shape the backend sends for a Herdr core that is too old.
    links.emit(
      web,
      needsUpdateLink(
        "herdr",
        "0.1.20",
        "Herdr 0.1.20 needs an update. Tauminus supports Herdr core protocol generation 1, version 0.1.22 or later",
        todayAt(14, 40),
      ),
    );
    await update.click();
    expect(app.settings.controller.request).toEqual({ group: "updates", host: web });
    expect(app.getState().hostTools).toBeUndefined();
  });

  it("opens a group's form inside Host tools, and a new group's, closing Settings", async () => {
    const { app, hosts } = await start(async () => {});
    await app.hosts.saveGroup({ name: "Ops", parent: null, settings: {} });
    const ops = app.hosts.getSnapshot().view.groups[0]!;
    app.hostActions.editGroupInHostTools("gone");
    expect(app.getState().hostTools).toBeUndefined();
    app.settings.open({ group: "terminal" });
    app.hostActions.editGroupInHostTools(ops.id);
    const tools = page.getByRole("dialog", { name: "Host tools" });
    await expect.element(tools.getByRole("heading", { name: "Edit group Ops" })).toBeVisible();
    expect(page.getByRole("dialog").elements()).toHaveLength(1);
    expect(app.settings.controller.request).toBeUndefined();
    await tools.getByRole("button", { name: "Cancel" }).click();
    await expect.element(tools.getByRole("button", { name: "New group" })).toBeVisible();
    await tools.getByRole("button", { name: "Close", exact: true }).click();

    app.hostActions.editGroupInHostTools(null);
    await expect.element(tools.getByRole("heading", { name: "New group" })).toBeVisible();
    await tools.getByRole("textbox", { name: "Name" }).fill("Edge");
    await tools.getByRole("button", { name: "Save" }).click();
    await vi.waitFor(async () =>
      expect((await hosts.list()).groups.map((group) => group.name).toSorted()).toEqual([
        "Edge",
        "Ops",
      ]),
    );
  });

  it("keeps a stopped tunnel's listener status during a delayed Duplicate", async () => {
    const forwards = fakeForwards((_host, rule) => rule);
    const { app, web } = await start(async () => {}, { forwards });
    const original = {
      id: "relay",
      label: "relay",
      kind: "dynamic" as const,
      port: 1080,
      bind: "loopback",
    };
    await app.hosts.saveHost({ ...hostOf(app, "web"), forwards: [original] });
    let release!: () => void;
    const hold = new Promise<void>((done) => {
      release = done;
    });
    vi.spyOn(forwards, "duplicate").mockImplementationOnce(async () => {
      await hold;
      const copy = { ...original, id: null, label: "relay copy" };
      await app.hosts.editForward(web, { kind: "save", rule: copy });
      return copy;
    });
    app.hostActions.openHostTools(web, false, "Tunnels");
    const tools = page.getByRole("dialog", { name: "Host tools" });
    const card = tools.getByRole("listitem", { name: "relay", exact: true });
    await card.getByRole("button", { name: "More actions for relay" }).click();
    await card.getByRole("button", { name: "Duplicate" }).click();
    try {
      await expect.element(card.getByRole("button", { name: "Start", exact: true })).toBeDisabled();
      await expect.element(card.getByText("Stopped", { exact: true })).toBeVisible();
    } finally {
      release();
    }
    await expect
      .element(tools.getByRole("listitem", { name: "relay copy", exact: true }))
      .toBeVisible();
    expect(app.forwards!.isRunning(web, original.id)).toBe(false);
  });

  it("keeps a stopped tunnel's listener status during a delayed Delete", async () => {
    const { app, hosts, web } = await start(async () => {}, {
      forwards: fakeForwards((_host, rule) => rule),
    });
    await app.hosts.saveHost({
      ...hostOf(app, "web"),
      forwards: [{ id: "relay", label: "relay", kind: "dynamic", port: 1080, bind: "loopback" }],
    });
    const write = hosts.editForward.bind(hosts);
    let release!: () => void;
    const hold = new Promise<void>((done) => {
      release = done;
    });
    vi.spyOn(hosts, "editForward").mockImplementationOnce(async (...args) => {
      await hold;
      return write(...args);
    });
    app.hostActions.openHostTools(web, false, "Tunnels");
    const tools = page.getByRole("dialog", { name: "Host tools" });
    const card = tools.getByRole("listitem", { name: "relay", exact: true });
    await card.getByRole("button", { name: "More actions for relay" }).click();
    await card.getByRole("button", { name: "Delete", exact: true }).click();
    await card.getByRole("button", { name: "Confirm delete" }).click();
    try {
      await expect.element(card.getByRole("button", { name: "Confirm delete" })).toBeDisabled();
      await expect.element(card.getByText("Stopped", { exact: true })).toBeVisible();
    } finally {
      release();
    }
    await expect.element(card).not.toBeInTheDocument();
    expect(app.forwards!.isRunning(web, "relay")).toBe(false);
  });

  it.each(["success", "failure"])(
    "keeps a pending tunnel save visible after dismissal is requested (%s)",
    async (outcome) => {
      const { app, hosts, web } = await start(async () => {}, {
        forwards: fakeForwards((_host, rule) => rule),
      });
      const write = hosts.editForward.bind(hosts);
      let release!: () => void;
      const held = new Promise<void>((done) => {
        release = done;
      });
      vi.spyOn(hosts, "editForward").mockImplementationOnce(async (...args) => {
        await held;
        if (outcome === "failure") throw new Error("Unable to write the tunnel");
        return write(...args);
      });
      app.hostActions.openHostTools(web, false, "Tunnels");
      const tools = page.getByRole("dialog", { name: "Host tools" });
      await tools.getByRole("button", { name: "New", exact: true }).click();
      const form = tools.getByRole("form", { name: "New tunnel" });
      const name = form.getByLabelText("Name", { exact: true });
      await name.fill("submitted");
      await form.getByLabelText("Target", { exact: true }).fill("localhost:3000");
      await form.getByLabelText("Listen port").fill("1080");
      await form.getByRole("button", { name: "Save", exact: true }).click();
      try {
        await expect.element(name).toBeDisabled();
        await expect.element(form.getByRole("button", { name: "Saving tunnel…" })).toBeVisible();
        await expect
          .element(form.getByRole("button", { name: "Cancel", exact: true }))
          .toBeDisabled();
        await expect
          .element(tools.getByRole("button", { name: "Close", exact: true }))
          .toBeDisabled();
        await userEvent.keyboard("{Escape}");
        await expect.element(form).toBeVisible();
        await expect
          .element(tools.getByRole("button", { name: "Discard", exact: true }))
          .not.toBeInTheDocument();
      } finally {
        release();
      }
      const failed = outcome === "failure";
      const error = form.getByText("Unable to write the tunnel");
      await expect.poll(() => form.query() === null || error.query() !== null).toBe(true);
      expect(error.query() !== null).toBe(failed);
      expect(name.query()?.getAttribute("value")).toBe(failed ? "submitted" : undefined);
      expect(name.query()?.hasAttribute("disabled")).toBe(failed ? false : undefined);
      expect(hostOf(app, "web").forwards.map((rule) => rule.label)).toEqual(
        failed ? [] : ["submitted"],
      );
      if (failed) {
        await form.getByRole("button", { name: "Cancel", exact: true }).click();
        await tools.getByRole("button", { name: "Keep editing" }).click();
        await form.getByRole("button", { name: "Save", exact: true }).click();
      }
      await expect.element(form).not.toBeInTheDocument();
      await app.hosts.load();
      expect(hostOf(app, "web").forwards.map((rule) => rule.label)).toEqual(["submitted"]);
    },
  );

  it("shows each tunnel's SSH host and live connection on This computer and in its editor", async () => {
    const links = linkHub();
    const { app, web } = await start(async () => {}, {
      forwards: fakeForwards((_host, rule) => rule),
      hostLinks: links.client,
    });
    const rule = {
      id: "relay",
      label: "relay",
      kind: "dynamic" as const,
      port: 1080,
      bind: "loopback",
    };
    const { added } = await app.projects.add({ host: web, path: "/api", name: "API service" });
    await app.hosts.saveHost({
      ...hostOf(app, "web"),
      forwards: [{ ...rule, project: added.id }],
    });
    await app.hosts.saveHost({
      ...hostOf(app, "db"),
      forwards: [{ ...rule, label: "database relay" }],
    });
    app.hostActions.openHostTools(null, false, "Tunnels");
    const tools = page.getByRole("dialog", { name: "Host tools" });
    const webCard = tools.getByRole("listitem", { name: "relay", exact: true });
    const dbCard = tools.getByRole("listitem", { name: "database relay", exact: true });
    await expect.element(webCard.getByText("Project · API service", { exact: true })).toBeVisible();
    await expect.element(dbCard.getByText("No project", { exact: true })).toBeVisible();
    links.emit(web, connectedLink([], null));
    await expect
      .element(webCard.getByText("SSH host web · Connected", { exact: true }))
      .toBeVisible();
    await expect
      .element(dbCard.getByText("SSH host db · Connecting", { exact: true }))
      .toBeVisible();
    await webCard.getByRole("button", { name: "More actions for relay" }).click();
    await webCard.getByRole("button", { name: "Edit", exact: true }).click();
    const form = tools.getByRole("form", { name: "Edit tunnel" });
    await expect.element(form.getByText("SSH host web · Connected", { exact: true })).toBeVisible();
    links.emit(web, connectingLink());
    await expect
      .element(form.getByText("SSH host web · Connecting", { exact: true }))
      .toBeVisible();
    await form.getByLabelText("Name", { exact: true }).fill("web edit");
    await form.getByRole("button", { name: "Save", exact: true }).click();
    await expect.poll(() => hostOf(app, "web").forwards[0]?.label).toBe("web edit");
    expect(hostOf(app, "db").forwards[0]?.label).toBe("database relay");
    await app.projects.remove(added.id);
    await expect
      .element(tools.getByRole("listitem", { name: "web edit" }).getByText("Project unavailable"))
      .toBeVisible();
  });

  it("opens Add forward from the Inspector with its project selected and saves it to the host", async () => {
    const { app, web } = await start(async () => {}, {
      forwards: fakeForwards((_host, rule) => rule),
    });
    const { added } = await app.projects.add({ host: web, path: "/api", name: "API" });
    app.hostActions.openHostTools(web, false, "Tunnels", added.id);
    const form = page.getByRole("form", { name: "New tunnel" });
    await expectPicked(picker(form, "Project"), added.id);
    await form.getByLabelText("Name", { exact: true }).fill("API docs");
    await form.getByLabelText(/^Listen port/).fill("4310");
    await form.getByLabelText(/^Target/).fill("localhost:3000");
    await form.getByRole("button", { name: "Save", exact: true }).click();
    await expect
      .element(page.getByRole("listitem", { name: "API docs" }).getByText("Project · API"))
      .toBeVisible();
    expect(hostOf(app, "web").forwards[0]?.project).toBe(added.id);
  });

  it.each(["mosh", "ssh"] as const)(
    "uses the live forwarding transport without an open %s terminal",
    async (protocol) => {
      const client = fakeForwards((_host, rule) => rule);
      const links = linkHub();
      const { app, web } = await start(async () => {}, {
        forwards: client,
        hostLinks: links.client,
      });
      await app.hosts.saveHost({
        ...hostOf(app, "web"),
        protocol,
        forwards: [{ id: "relay", label: "relay", kind: "dynamic", port: 1080, bind: "loopback" }],
      });
      app.hostActions.openHostTools(null, false, "Tunnels");
      const tools = page.getByRole("dialog", { name: "Host tools" });
      const card = tools.getByRole("listitem", { name: "relay", exact: true });
      // A link nothing has connected yet reads as connecting.
      const fallback = protocol === "mosh" ? "Status unknown" : "Connecting";
      await expect
        .element(card.getByText("SSH host web · " + fallback, { exact: true }))
        .toBeVisible();
      await card.getByRole("button", { name: "Start", exact: true }).first().click();
      await choose(picker(tools, "Target host"), web);
      const headerScope = protocol === "ssh" ? "Supervised SSH link" : "Terminal connection";
      // The header says the scope in its tip.
      await vi.waitFor(() =>
        expect(
          tools.element().querySelector(".tm-host-tools-state")?.getAttribute("data-tip"),
        ).toMatch(new RegExp(`^${headerScope}: `)),
      );
      await expect
        .element(card.getByText("SSH host web · Connected", { exact: true }))
        .toBeVisible();
      await card.getByRole("button", { name: "More actions for relay" }).click();
      await card.getByRole("button", { name: "Edit", exact: true }).click();
      const form = tools.getByRole("form", { name: "Edit tunnel" });
      await expect
        .element(form.getByText("SSH host web · Connected", { exact: true }))
        .toBeVisible();
      const status = client.status.bind(client);
      vi.spyOn(client, "status").mockImplementation(async () =>
        (await status()).map((row) => Object.assign({}, row, { transportConnected: false })),
      );
      await app.forwards!.refresh();
      await expect
        .element(form.getByText("SSH host web · " + fallback, { exact: true }))
        .toBeVisible();
      await form.getByRole("button", { name: "Cancel", exact: true }).click();
      await app.forwards!.stop(web, "relay");
      await expect
        .element(card.getByText("SSH host web · " + fallback, { exact: true }))
        .toBeVisible();
    },
  );

  it("keeps two overlapping tunnel card deletions after reloading the host", async () => {
    const { app, hosts, web } = await start(async () => {}, {
      forwards: fakeForwards((_host, rule) => rule),
    });
    const host = hostOf(app, "web");
    await app.hosts.saveHost({
      ...host,
      forwards: ["one", "two", "keep"].map((id) => ({
        id,
        label: id,
        kind: "dynamic",
        port: 1080,
        bind: "loopback",
      })),
    });
    let release!: () => void;
    const hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    const mutate = hosts.editForward.bind(hosts);
    const writing = vi.spyOn(hosts, "editForward").mockImplementation(async (...args) => {
      await hold;
      return mutate(...args);
    });
    app.hostActions.openHostTools(web, false, "Tunnels");
    const tools = page.getByRole("dialog", { name: "Host tools" });
    const remove = async (name: string) => {
      const card = tools.getByRole("listitem", { name, exact: true });
      await card.getByRole("button", { name: `More actions for ${name}` }).click();
      await card.getByRole("button", { name: "Delete", exact: true }).click();
      await card.getByRole("button", { name: "Confirm delete" }).click();
    };
    try {
      await remove("one");
      await remove("two");
      expect(writing).toHaveBeenCalledTimes(2);
    } finally {
      release();
    }
    await expect
      .element(tools.getByRole("listitem", { name: "two", exact: true }))
      .not.toBeInTheDocument();
    await app.hosts.load();
    expect(hostOf(app, "web").forwards.map((rule) => rule.id)).toEqual(["keep"]);
  });

  it("keeps a delayed SSH question visible while creating another tunnel", async () => {
    const forwards = fakeForwards((_host, rule) => rule);
    let ready!: () => void;
    const delayed = new Promise<void>((resolve) => {
      ready = resolve;
    });
    vi.spyOn(forwards, "start").mockImplementation(async (_host, _rule, ask) => {
      await delayed;
      await ask({ kind: "password", endpoint: "web.test" });
      return 4310;
    });
    const { app, web } = await start(async () => {}, { forwards });
    await app.hosts.saveHost({
      ...hostOf(app, "web"),
      forwards: [{ id: "socks", label: "socks", kind: "dynamic", port: 1080, bind: "loopback" }],
    });
    app.hostActions.openHostTools(web, false, "Tunnels");
    const tools = page.getByRole("dialog", { name: "Host tools" });
    await tools.getByRole("button", { name: "Start", exact: true }).click();
    await tools.getByRole("button", { name: "New", exact: true }).click();
    ready();
    await expect.element(page.getByText("web.test", { exact: false }).last()).toBeVisible();
    const password = page.getByLabelText("Password", { exact: true });
    await expect.element(password).toBeVisible();
    await expect.element(tools.getByRole("form", { name: "New tunnel" })).toBeInTheDocument();
  });

  it("selects the existing preview and counts only the stopped tunnel's tabs", async () => {
    const forwards = fakeForwards((_host, rule) => rule);
    const { app, web, db } = await start(async () => {}, { forwards });
    const host = hostOf(app, "web");
    await app.hosts.saveHost({
      ...host,
      forwards: [
        {
          id: "service",
          label: "Service",
          kind: "local",
          bind: "loopback",
          port: 4310,
          toHost: "localhost",
          toPort: 3000,
          project: "project",
        },
      ],
    });
    await app.forwards!.start(web, "service");
    const showPreview = (hostId: string, rule: string, project = "project") =>
      app.workspace.openPreview({ host: hostId, project }, rule);
    const first = showPreview(web, "service");
    showPreview(web, "service");
    showPreview(web, "other", "other-project");
    showPreview(db, "service");
    app.hostActions.openHostTools(web, false, "Tunnels");
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    const card = dialog.getByRole("listitem", { name: "Service" });
    await expect.element(card.getByText("1 tab", { exact: true })).toBeVisible();
    await card.getByRole("button", { name: "Open preview" }).click();
    expect(app.workspace.activeTab?.id).toBe(first);
    app.hostActions.openHostTools(web, false, "Tunnels");
    await card.getByRole("button", { name: "Stop", exact: true }).click();
    await expect.element(card.getByText("Stopped. 1 preview tab lost the service.")).toBeVisible();
  });

  it("keeps the active pane and running work when changing targets or editing inside Host tools", async () => {
    // Slow ticks keep the transfer running for the whole test.
    const files = fakeFiles({ tickMs: 60_000 });
    const forwards = fakeForwards((_host, rule) => rule);
    const agents = new FakeAgents(createFakeAgentSession);
    const stopTunnel = vi.spyOn(forwards, "stop");
    const stopTransfer = vi.spyOn(files, "cancel");
    const stopTransfers = vi.spyOn(files, "cancelGroup");
    const startAgent = vi.spyOn(agents, "start");
    const cancelAgent = vi.spyOn(agents, "cancel");
    const { app, web } = await start(async () => {}, {
      files,
      forwards,
      agents: async () => agents,
      inventory: new FakeSessionInventory(),
    });

    // A transfer, a tunnel and a managed agent run before Host tools opens.
    const sftp = await files.open(web, () => Promise.reject(new Error("no prompt")));
    const transfer = await files.download(sftp.id, "/home/ops/app.log", "/home/me", false);
    const running = async () =>
      (await files.transfers()).find((t) => t.id === transfer)?.status.kind;
    expect(await running()).toBe("transferring");
    await app.forwards!.start(web, "db-tunnel");
    expect(app.forwards!.isRunning(web, "db-tunnel")).toBe(true);
    // The managed agent uses tmux on a host the fake session reaches.
    await app.hosts.saveHost({ label: "build", address: "reconnect.test", tags: [] });
    const build = hostOf(app, "build");
    await app.settings.client!.override(build.id, "agents.defaultRuntime", "tmux");
    await fakePreflight().run(build.id);
    app.tabs.connectHost(build);
    await page.getByLabelText("New tab", { exact: true }).click();
    await page.getByRole("menuitem", { name: "Codex", exact: true }).click();
    const agentPane = () => terminals(app).find((t) => t.controller.spec.kind === "runtime");
    await vi.waitFor(() => expect(agentPane()).toBeDefined());
    expect(startAgent).toHaveBeenCalledOnce();
    const agent = await startAgent.mock.results[0]!.value;

    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    const active = app.workspace.activeTab;
    const pane = active?.focused;
    const terminal = terminals(app).find((t) => t.controller.spec.kind === "local")!.controller
      .terminal;
    await new Promise<void>((done) => terminal.write("line\r\n".repeat(150), done));
    terminal.scrollToLine(3);
    expect(terminal.buffer.active.viewportY).toBe(3);
    app.hostActions.openHostTools(null);
    const tools = page.getByRole("dialog", { name: "Host tools" });
    const target = picker(tools, "Target host");
    await expectPicked(target, "");
    expect(tools.getByRole("button", { name: "Edit host" }).elements()).toHaveLength(0);
    await choose(target, web);
    await expect.element(tools.getByText(/^([^@ ]+@)?web\.test(:\d+)?$/u)).toBeVisible();
    await hostAction(tools, "Edit host");
    await expect.element(tools.getByRole("heading", { name: "Edit web" })).toBeVisible();
    expect(page.getByRole("dialog").elements()).toHaveLength(1);
    await tools.getByRole("button", { name: "Cancel" }).click();
    await hostAction(tools, "Add host");
    await expect.element(tools.getByRole("heading", { name: "Add host" })).toBeVisible();
    expect(page.getByRole("dialog").elements()).toHaveLength(1);
    await tools.getByRole("button", { name: "Cancel" }).click();
    await tools.getByRole("button", { name: "Close", exact: true }).click();
    await expect.element(tools).not.toBeInTheDocument();
    expect(app.workspace.activeTab).toBe(active);
    expect(app.workspace.activeTab?.focused).toBe(pane);
    expect(terminal.buffer.active.viewportY).toBe(3);

    // Closing Host tools stopped none of the work.
    await app.forwards!.refresh();
    expect(stopTransfer).not.toHaveBeenCalled();
    expect(stopTransfers).not.toHaveBeenCalled();
    expect(await running()).toBe("transferring");
    expect(stopTunnel).not.toHaveBeenCalled();
    expect(app.forwards!.isRunning(web, "db-tunnel")).toBe(true);
    expect(cancelAgent).not.toHaveBeenCalled();
    expect(agents.cancels).toEqual([]);
    expect(agentPane()).toBeDefined();

    // Control: each spy sees a stop when one happens.
    await files.cancel(transfer);
    expect(stopTransfer).toHaveBeenCalledExactlyOnceWith(transfer);
    await app.forwards!.stop(web, "db-tunnel");
    expect(stopTunnel).toHaveBeenCalledExactlyOnceWith(web, "db-tunnel");
    await agents.cancel(agent);
    expect(cancelAgent).toHaveBeenCalledExactlyOnceWith(agent);
    expect(agents.cancels).toEqual([agent]);
  });

  it("verifies a new host inside Host tools and selects it after an explicit save", async () => {
    const { app } = await start(async () => {});
    app.hostActions.openHostTools(null);
    const tools = page.getByRole("dialog", { name: "Host tools" });
    await hostAction(tools, "Add host");
    await tools.getByRole("textbox", { name: "Quick connect" }).fill("ops@prompt.test");
    await tools.getByRole("button", { name: "Connect & check environment" }).click();
    const steps = tools.getByRole("list", { name: "Add host steps" });
    await expect
      .element(steps.getByRole("listitem").filter({ hasText: "Verify identity" }))
      .toHaveAttribute("aria-current", "step");
    expect(page.getByRole("dialog").elements()).toHaveLength(1);
    expect(app.hosts.getSnapshot().view.hosts.some((h) => h.address === "prompt.test")).toBe(false);
    await tools.getByRole("button", { name: "Back" }).click();
    await tools.getByRole("button", { name: "Save host" }).click();
    const target = picker(tools, "Target host");
    await vi.waitFor(() => {
      const saved = app.hosts.getSnapshot().view.hosts.find((h) => h.address === "prompt.test");
      expect(saved).toBeDefined();
      expect(pickedValue(target)).toBe(saved!.id);
    });
    expect(page.getByRole("dialog").elements()).toHaveLength(1);
  });

  it("keeps the foreground agent in the same terminal across Host tools", async () => {
    // Model a coding CLI waiting for its next instruction with the fake shell's
    // interactive foreground command. Each instance accepts its own answer.
    const close = vi.fn<() => void>();
    const write = vi.fn<(data: string) => void>();
    const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
      const session = await fakeSessions.open(spec, size, events);
      const send = session.write.bind(session);
      const end = session.close.bind(session);
      session.write = (data) => {
        write(data);
        return send(data === "codex\r" ? "ask Agent instruction?\r" : data);
      };
      session.close = () => {
        close();
        return end();
      };
      return session;
    });
    const { app, web } = await start(async () => {}, { sessions: { open } });
    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    const controller = terminals(app)[0]!.controller;
    const screen = () => {
      const buffer = controller.terminal.buffer.active;
      return Array.from({ length: buffer.length }, (_, i) =>
        buffer.getLine(i)?.translateToString(true),
      ).join("\n");
    };
    await vi.waitFor(() => expect(controller.getStatus().kind).toBe("running"));
    controller.type("codex\r");
    await vi.waitFor(() => expect(screen()).toContain("Agent instruction?"));
    const opened = open.mock.calls.length;
    const sent = write.mock.calls.length;
    app.hostActions.openHostTools(web);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    await dialog.getByRole("button", { name: "Close", exact: true }).click();
    expect(close).not.toHaveBeenCalled();
    expect(open).toHaveBeenCalledTimes(opened);
    expect(write).toHaveBeenCalledTimes(sent);
    controller.type("continue reviewing\r");
    await vi.waitFor(() => expect(screen()).toContain("answer: continue reviewing"));
  });

  it("shows the nearest inherited connection values and keeps overrides when moving a host", async () => {
    const { app, web } = await start(async () => {});
    await app.hosts.saveGroup({
      name: "Parent",
      settings: { user: "operator", port: 2222, identity: "vault-key", forwardAgent: true },
    });
    const parent = app.hosts.getSnapshot().view.groups[0]!;
    await app.hosts.saveGroup({
      name: "Child",
      parent: parent.id,
      settings: { port: 2022, forwardAgent: false },
    });
    const child = app.hosts.getSnapshot().view.groups.find((g) => g.name === "Child")!;
    await app.hosts.saveHost({ id: web, label: "web", address: "web.test", group: child.id });
    app.hostActions.openHostTools(web, true);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    await expect.element(dialog.getByText("Inherited from Parent: operator")).toBeVisible();
    await expect.element(dialog.getByText("Inherited from Child: 2022")).toBeVisible();
    const port = dialog.getByRole("textbox", { name: /^Port/u });
    const identity = picker(dialog, "Identity from the vault");
    expect(identity.element().querySelector(".tm-select-value")?.textContent).toBe(
      "Inherited from Parent: Saved identity",
    );
    await dialog.getByText("Session", { exact: true }).click();
    const forwarding = picker(dialog, "Forward the SSH agent (ssh -A)");
    expect(forwarding.element().querySelector(".tm-select-value")?.textContent).toBe(
      "Inherited from Child: Off",
    );
    const protocol = picker(dialog, "Protocol");
    await choose(protocol, "telnet");
    await expect.element(port).toHaveAttribute("placeholder", "23");
    expect(dialog.getByText("Inherited from Child: 2022").elements()).toHaveLength(0);
    // Telnet keeps the Session settings it uses and drops the SSH agent.
    await expect.element(picker(dialog, "Character set")).toBeVisible();
    expect(forwarding.query()).toBeNull();
    await choose(protocol, "ssh");
    await port.fill("65536");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    await expect.element(port).toHaveAttribute("aria-invalid", "true");
    await expect.element(dialog.getByText("Port must be 1 to 65535")).toBeVisible();
    expect(
      app.hosts.getSnapshot().view.hosts.find((h) => h.id === web)?.settings.port ?? null,
    ).toBeNull();
    await port.fill("3022");
    await choose(picker(dialog, "Group"), parent.id);
    await expect.element(port).toHaveValue("3022");
    expect(forwarding.element().querySelector(".tm-select-value")?.textContent).toBe(
      "Inherited from Parent: On",
    );
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    await expect.element(dialog.getByRole("button", { name: "Host actions" })).toBeVisible();
    expect(app.hosts.getSnapshot().view.hosts.find((h) => h.id === web)).toMatchObject({
      group: parent.id,
      settings: { port: 3022 },
    });
  });

  it("filters target hosts, keeps a favourite across edits, and round-trips multiline notes", async () => {
    const { app, web, db } = await start(async () => {});
    await app.hosts.saveHost({ id: web, label: "web", address: "web.test", tags: ["prod"] });
    app.hostActions.openHostTools(web);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    const target = picker(dialog, "Target host");
    const favourite = dialog.getByRole("button", { name: "Favourite", exact: true });
    await favourite.click();
    await expect.element(favourite).toHaveAttribute("aria-pressed", "true");
    await hostAction(dialog, "Edit host");
    await dialog.getByRole("textbox", { name: "Notes" }).fill("Bastion\nChange window");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    await expect.element(favourite).toHaveAttribute("aria-pressed", "true");
    expect(app.hosts.getSnapshot().view.hosts.find((h) => h.id === web)?.notes).toBe(
      "Bastion\nChange window",
    );
    const only = dialog.getByRole("checkbox", { name: "Favourites only" });
    // The filters sit behind one button; a click outside them closes it.
    await openFilter(dialog);
    await only.click();
    expect(await optionValues(target)).toEqual(["", web]);
    await openFilter(dialog);
    await only.click();
    await choose(target, db);
    await openFilter(dialog);
    await choose(picker(dialog, "Filter by tag"), "prod");
    await expectPicked(target, "");
    await choose(target, web);
    await openFilter(dialog);
    await only.click();
    await favourite.click();
    await expectPicked(target, "");
    expect(app.hosts.getSnapshot().view.hosts.find((h) => h.id === web)).toMatchObject({
      favourite: false,
      notes: "Bastion\nChange window",
    });
  });

  it("reconnects only on request and asks before deleting the selected host", async () => {
    const reconnect = vi.fn<HostLinkClient["reconnect"]>(async () => {});
    const { app, web } = await start(async () => {}, {
      hostLinks: {
        subscribe: (_id, emit) => {
          emit(connectingLink());
          return () => {};
        },
        reconnect,
        cancel: async () => {},
        disable: async () => {},
      },
    });
    app.hostActions.openHostTools(null);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    await openHostActions(dialog);
    for (const action of ["Edit host", "Delete host…", "Rescan sessions", "Reconnect"]) {
      expect(page.getByRole("menuitem", { name: action }).elements()).toHaveLength(0);
    }
    await userEvent.keyboard("{Escape}");
    await expect.element(dialog.getByRole("heading", { name: "This device" })).toBeVisible();
    await expect.element(dialog.getByText("Not needed", { exact: true })).not.toBeInTheDocument();
    await expect.element(picker(dialog, "Target host")).toBeVisible();
    await choose(picker(dialog, "Target host"), web);
    expect(reconnect).not.toHaveBeenCalled();
    await dialog.getByRole("button", { name: "Reconnect" }).click();
    expect(reconnect).toHaveBeenCalledWith(web, expect.any(Function));
    await hostAction(dialog, "Delete host…");
    expect(app.hosts.getSnapshot().view.hosts.some((h) => h.id === web)).toBe(true);
    // The question names what is open; with nothing open it is one button.
    const question = page.getByRole("dialog", { name: "Delete web from Tauminus?" });
    await question.getByRole("button", { name: "Delete host" }).click();
    await expectPicked(picker(dialog, "Target host"), "");
    expect(app.hosts.getSnapshot().view.hosts.some((h) => h.id === web)).toBe(false);
  });

  it("guards the tree editor's unsaved notes through Escape, Close and a scrim press until discarded", async () => {
    const { app, web } = await start(async () => {});
    app.windowLayout.showTree();
    await page.getByRole("button", { name: "More actions for web" }).click();
    await page.getByRole("menuitem", { name: "Edit host" }).click();
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    const notes = dialog.getByRole("textbox", { name: "Notes" });
    await notes.fill("pending maintenance");
    const scrim = dialog.element().parentElement!;
    for (const close of [
      () => userEvent.keyboard("{Escape}"),
      () => dialog.getByRole("button", { name: "Close", exact: true }).click(),
      () => scrim.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true })),
    ]) {
      await close();
      await dialog.getByRole("button", { name: "Keep editing" }).click();
      await expect.element(notes).toHaveValue("pending maintenance");
    }
    await dialog.getByRole("button", { name: "Close", exact: true }).click();
    await dialog.getByRole("button", { name: "Discard", exact: true }).click();
    expect(dialog.elements()).toHaveLength(0);
    expect(app.hosts.getSnapshot().view.hosts.find((h) => h.id === web)?.notes).toBe("");
  });

  it("finishes deleting one host while preserving another host's open draft", async () => {
    const { app, web, db, hosts } = await start(async () => {});
    const remove = hosts.deleteHost.bind(hosts);
    let release!: () => void;
    const wait = new Promise<void>((done) => {
      release = done;
    });
    const pending = vi.spyOn(hosts, "deleteHost").mockImplementation(async (id) => {
      await wait;
      return remove(id);
    });
    app.hostActions.openHostTools(web);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    // The delete runs under the store's guard, whichever view started it.
    const deleting = app.hosts.deleteHost(web);
    await vi.waitFor(() => expect(pending).toHaveBeenCalledWith(web));
    const target = picker(dialog, "Target host");
    await choose(target, db);
    await hostAction(dialog, "Edit host");
    const notes = dialog.getByRole("textbox", { name: "Notes" });
    await notes.fill("db draft");
    release();
    await deleting;
    await vi.waitFor(() =>
      expect(app.hosts.getSnapshot().view.hosts.some((h) => h.id === web)).toBe(false),
    );
    await expectPicked(target, db);
    await expect.element(notes).toHaveValue("db draft");
  });

  it.each(["success", "failure"])(
    "keeps the new target when a previous favourite change ends in %s",
    async (outcome) => {
      const { app, db, web } = await start(async () => {});
      await app.hosts.setFavourite(web, true);
      await app.hosts.setFavourite(db, true);
      const update = app.hosts.setFavourite.bind(app.hosts);
      let reply!: () => void;
      const wait = new Promise<void>((resolve) => {
        reply = resolve;
      });
      const pending = vi.spyOn(app.hosts, "setFavourite").mockImplementation(async (id, value) => {
        await wait;
        if (outcome === "failure") throw new Error("Old target favourite failed");
        await update(id, value);
      });
      app.hostActions.openHostTools(web);
      const dialog = page.getByRole("dialog", { name: "Host tools" });
      await openFilter(dialog);
      await dialog.getByRole("checkbox", { name: "Favourites only" }).click();
      await dialog.getByRole("button", { name: "Favourite", exact: true }).click();
      const target = picker(dialog, "Target host");
      await choose(target, db);
      await hostAction(dialog, "Edit host");
      const notes = dialog.getByRole("textbox", { name: "Notes" });
      await notes.fill("notes for db");
      reply();
      await pending.mock.results[0]!.value.catch(() => {});
      await expectPicked(target, db);
      await expect.element(notes).toHaveValue("notes for db");
      await dialog.getByRole("button", { name: "Save", exact: true }).click();
      expect(dialog.getByText("Old target favourite failed").elements()).toHaveLength(0);
    },
  );

  it("holds Add and Edit on the same target while removing it from a favourites-only picker", async () => {
    const { app, web } = await start(async () => {});
    await app.hosts.setFavourite(web, true);
    const update = app.hosts.setFavourite.bind(app.hosts);
    let finish!: () => void;
    const wait = new Promise<void>((resolve) => {
      finish = resolve;
    });
    vi.spyOn(app.hosts, "setFavourite").mockImplementation(async (id, value) => {
      await wait;
      await update(id, value);
    });
    app.hostActions.openHostTools(web);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    await openFilter(dialog);
    await dialog.getByRole("checkbox", { name: "Favourites only" }).click();
    await dialog.getByRole("button", { name: "Favourite", exact: true }).click();
    await openHostActions(dialog);
    await expect.element(page.getByRole("menuitem", { name: "Add host" })).toBeDisabled();
    await expect.element(page.getByRole("menuitem", { name: "Edit host" })).toBeDisabled();
    await userEvent.keyboard("{Escape}");
    finish();
    await expectPicked(picker(dialog, "Target host"), "");
  });

  it.each(["success", "failure"])(
    "holds both forms until a same-target deletion settles with %s",
    async (outcome) => {
      const { app, web, db, hosts } = await start(async () => {});
      const remove = hosts.deleteHost.bind(hosts);
      let release!: () => void;
      const waiting = new Promise<void>((resolve) => {
        release = resolve;
      });
      vi.spyOn(hosts, "deleteHost").mockImplementation(async (id) => {
        await waiting;
        if (outcome === "failure") throw new Error("Delete refused");
        return remove(id);
      });
      app.hostActions.openHostTools(web);
      const dialog = page.getByRole("dialog", { name: "Host tools" });
      const add = page.getByRole("menuitem", { name: "Add host" });
      const edit = page.getByRole("menuitem", { name: "Edit host" });
      const target = picker(dialog, "Target host");
      const deleteButton = page.getByRole("menuitem", { name: "Delete host…" });
      const deleting = app.hosts.deleteHost(web).catch(() => {});
      await openHostActions(dialog);
      await expect.element(add).toBeDisabled();
      await expect.element(edit).toBeDisabled();
      await expect.element(deleteButton).toBeDisabled();
      await userEvent.keyboard("{Escape}");
      await choose(target, db);
      await openHostActions(dialog);
      await expect.element(add).toBeEnabled();
      await expect.element(edit).toBeEnabled();
      await userEvent.keyboard("{Escape}");
      await choose(target, web);
      await openHostActions(dialog);
      await expect.element(add).toBeDisabled();
      await expect.element(edit).toBeDisabled();
      release();
      await deleting;
      await expect.element(add).toBeEnabled();
      // A delete this dialog did not ask for leaves its target as "Saved host
      // unavailable"; a failed one leaves the host.
      await expectPicked(target, web);
      expect(app.hosts.getSnapshot().view.hosts.some((h) => h.id === web)).toBe(
        outcome === "failure",
      );
    },
  );

  it.each([
    { initialEdit: true, success: true },
    { initialEdit: false, success: false },
  ])(
    "keeps a pending deletion guarded after reopening (initialEdit=$initialEdit, success=$success)",
    async ({ initialEdit, success }) => {
      const { app, hosts, web } = await start(async () => {});
      const remove = hosts.deleteHost.bind(hosts);
      let finish!: () => void;
      const waiting = new Promise<void>((resolve) => {
        finish = resolve;
      });
      const request = vi.spyOn(hosts, "deleteHost").mockImplementation(async (id) => {
        await waiting;
        if (!success) throw new Error("Delete refused");
        return remove(id);
      });
      app.hostActions.openHostTools(web);
      const dialog = page.getByRole("dialog", { name: "Host tools" });
      const firstRequest = app.hosts.deleteHost(web).catch(() => {});
      const sameRequest = app.hosts.deleteHost(web);
      await dialog.getByRole("button", { name: "Close", exact: true }).click();
      await expect.element(dialog).not.toBeInTheDocument();
      app.hostActions.openHostTools(web, initialEdit);
      await openHostActions(dialog);
      const edit = page.getByRole("menuitem", { name: "Edit host" });
      const add = page.getByRole("menuitem", { name: "Add host" });
      await expect.element(edit).toBeDisabled();
      await expect.element(add).toBeDisabled();
      await expect.element(page.getByRole("menuitem", { name: "Delete host…" })).toBeDisabled();
      expect(request).toHaveBeenCalledTimes(1);
      finish();
      const outcome = await sameRequest.then(
        () => "deleted",
        (error: Error) => error.message,
      );
      await firstRequest;
      expect(outcome).toBe(success ? "deleted" : "Delete refused");
      await expect.element(add).toBeEnabled();
      expect(app.hosts.getSnapshot().view.hosts.some((host) => host.id === web)).toBe(!success);
      expect(edit.elements()).toHaveLength(success ? 0 : 1);
      if (!success) await edit.click();
      expect(dialog.getByRole("textbox", { name: "Notes" }).elements()).toHaveLength(
        success ? 0 : 1,
      );
    },
  );

  it("shows a Telnet host connected while its session runs and disconnected after it drops, and a Mosh client's state", async () => {
    const { app } = await start(async () => {});
    await app.hosts.saveHost({
      label: "router",
      address: "router.lan",
      protocol: "telnet",
      tags: [],
    });
    await app.hosts.saveHost({ label: "edge", address: "edge.lan", protocol: "mosh", tags: [] });
    const router = hostOf(app, "router");
    const edge = hostOf(app, "edge");
    const opened = (host: typeof router) => {
      app.tabs.connectHost(host);
      return app.workspace.terminal(app.workspace.activeTab!.focused)!;
    };
    const telnet = opened(router);
    await vi.waitFor(() => expect(telnet.getStatus().kind).toBe("running"));
    const mosh = opened(edge);
    await vi.waitFor(() => expect(mosh.getStatus().kind).toBe("running"));
    // Another tab is in front of both.
    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    app.hostActions.openHostTools(router.id);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    const axes = statusAxes(dialog);
    /** The status line beside the host's name, which says the whole state in its tip. */
    const connection = async (text: string) => {
      await expect
        .poll(() =>
          dialog.element().querySelector(".tm-host-tools-state")?.getAttribute("data-tip"),
        )
        .toBe(text);
    };
    await axes(
      "Connected with 1 session",
      "Not read for Telnet hosts",
      "Live, from open terminals",
    );
    await connection("Connected with 1 session");
    const reconnect = dialog.getByRole("button", { name: "Reconnect" });
    await expect.element(reconnect).toBeDisabled();
    await new Promise<void>((done) => telnet.terminal.write("before disconnect\r\n", done));
    telnet.type("drop\r");
    await axes(
      "Disconnected: the connection was lost",
      "Not read for Telnet hosts",
      "Live, from open terminals",
    );
    await connection("Disconnected: the connection was lost");
    await reconnect.click();
    await connection("Connected with 1 session");
    expect(telnet.getStatus().kind).toBe("running");
    expect(telnet.screenSnapshot()).toContain("before disconnect");
    await expect.element(reconnect).toBeDisabled();

    await choose(picker(dialog, "Target host"), edge.id);
    const running = "Mosh client running with 1 session. Remote health unknown";
    await axes(running, "Not read for Mosh hosts", "Live, from open terminals");
    await connection(running);
    mosh.type("drop\r");
    await axes(
      "Disconnected: the connection was lost",
      "Not read for Mosh hosts",
      "Live, from open terminals",
    );
  });

  it("reads only the panes opened over the host's protocol after it changes", async () => {
    const { app } = await start(async () => {});
    await app.hosts.saveHost({
      label: "router",
      address: "router.lan",
      protocol: "telnet",
      tags: [],
    });
    const router = hostOf(app, "router");
    app.tabs.connectHost(router);
    const telnet = app.workspace.terminal(app.workspace.activeTab!.focused)!;
    await vi.waitFor(() => expect(telnet.getStatus().kind).toBe("running"));
    expect((await app.tabs.newLocalTerminal()).ok).toBe(true);
    // The Telnet pane stays open while the host moves to Mosh.
    await app.hosts.saveHost({
      id: router.id,
      label: "router",
      address: "router.lan",
      protocol: "mosh",
      tags: [],
    });
    app.hostActions.openHostTools(router.id);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    const axes = statusAxes(dialog);
    const idle = "No open session. Connects when a terminal opens";
    await axes(idle, "Not read for Mosh hosts", "Not read yet");
    const reconnect = dialog.getByRole("button", { name: "Reconnect" });
    // Its loss is the Telnet pane's: Reconnect for the Mosh host does not reach it.
    telnet.type("drop\r");
    await vi.waitFor(() => expect(telnet.getStatus().kind).toBe("failed"));
    await axes(idle, "Not read for Mosh hosts", "Not read yet");
    await expect.element(reconnect).toBeDisabled();
    expect(telnet.getStatus().kind).toBe("failed");
    expect(telnet.spec.kind).toBe("telnet");
  });

  it("excludes an open pane after the saved host changes protocol", async () => {
    const { app } = await start(async () => {});
    await app.hosts.saveHost({
      label: "router",
      address: "router.lan",
      protocol: "telnet",
      tags: [],
    });
    const router = hostOf(app, "router");
    app.tabs.connectHost(router);
    const telnet = app.activeController()!;
    await vi.waitFor(() => expect(telnet.getStatus().kind).toBe("running"));
    app.hostActions.openHostTools(router.id);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    await hostAction(dialog, "Edit host");
    await choose(picker(dialog, "Protocol"), "mosh");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    await expect
      .element(
        dialog
          .getByText("No open session. Connects when a terminal opens", { exact: true })
          .first(),
      )
      .toBeVisible();
    expect(telnet.getStatus().kind).toBe("running");
  });

  it("shows connection, runtime and freshness apart across a disconnect with cached facts", async () => {
    const links = linkHub();
    const { app, web } = await start(async () => {}, { hostLinks: links.client });
    const readAt = todayAt(14, 32);
    await fakeInventory.run(web);
    const factsSeen = observedAt(fakeInventory.now, Date.now());
    fakeInventory.failChecksWith = "ssh: timed out";
    await fakeInventory.run(web);
    const emit = (link: LinkView) => links.emit(web, link);
    app.hostActions.openHostTools(web);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    const axes = statusAxes(dialog);
    await axes("Connecting", "Not checked yet", "Not read yet");
    await expect
      .element(
        dialog.getByText(`tmux 3.4, seen at ${factsSeen}. Latest check failed: ssh: timed out`),
      )
      .toBeVisible();
    emit(connectedLink(["tmux"], readAt));
    await axes("Connected", "Running tmux", "Live, read at 14:32");
    emit(unreachableLink(readAt + 60_000, "Connection refused"));
    await axes(
      "Unreachable since 14:33: Connection refused",
      "Unverifiable, last seen running tmux",
      "Cached at 14:32",
    );
    await expect
      .element(dialog.getByText("Unreachable since 14:33: Connection refused").first())
      .toBeVisible();
    emit(stateUnavailableLink("Current remote state is unavailable."));
    await axes("Connected", "Unverifiable, last seen running tmux", "Cached at 14:32");
    await expect
      .element(dialog.getByText("Could not be read: Current remote state is unavailable."))
      .toBeVisible();
  });

  it("keeps Connected and follows a Rescan that finds Herdr gone while tmux stays", async () => {
    const links = linkHub();
    const readAt = todayAt(14, 32);
    const scan = vi
      .fn<SessionInventoryClient["scan"]>()
      .mockResolvedValueOnce(scanOf(readAt + 60_000, "running"))
      .mockResolvedValueOnce(scanOf(readAt + 10 * 60_000, "absent"));
    const { app, web } = await start(async () => {}, {
      hostLinks: links.client,
      inventory: { get: async () => scanOf(null, "absent"), scan },
    });
    app.hostActions.openHostTools(web);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    const axes = statusAxes(dialog);
    links.emit(web, connectedLink(["herdr", "tmux"], readAt));
    // The scan after connecting confirms both.
    await vi.waitFor(() => expect(scan).toHaveBeenCalledTimes(1));
    await axes("Connected", "Running Herdr and tmux", "Live, read at 14:33");
    await hostAction(dialog, "Rescan sessions");
    await axes("Connected", "Running tmux", "Live, read at 14:42");
    expect(scan).toHaveBeenCalledTimes(2);
  });

  it("reads a Rescan while the host state stays unreadable and reports that apart", async () => {
    const links = linkHub();
    const readAt = todayAt(14, 32);
    const scan = vi
      .fn<SessionInventoryClient["scan"]>()
      .mockResolvedValueOnce(scanOf(readAt + 60_000, "running"))
      .mockResolvedValueOnce(scanOf(readAt + 10 * 60_000, "absent"));
    const { app, web } = await start(async () => {}, {
      hostLinks: links.client,
      inventory: { get: async () => scanOf(null, "absent"), scan },
    });
    app.hostActions.openHostTools(web);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    const axes = statusAxes(dialog);
    links.emit(web, connectedLink(["herdr", "tmux"], readAt));
    await vi.waitFor(() => expect(scan).toHaveBeenCalledTimes(1));
    await axes("Connected", "Running Herdr and tmux", "Live, read at 14:33");
    const journal = "The agent journal is malformed.";
    links.emit(web, stateUnavailableLink(journal));
    await axes("Connected", "Unverifiable, last seen running Herdr and tmux", "Cached at 14:33");
    const state = dialog.getByText(`Could not be read: ${journal}`, { exact: true });
    await expect.element(state).toBeVisible();
    await hostAction(dialog, "Rescan sessions");
    await axes("Connected", "Running tmux", "Live, read at 14:42");
    // The journal still does not read; that stays on its own line.
    await expect.element(state).toBeVisible();
    expect(scan).toHaveBeenCalledTimes(2);
  });

  it("shows inherited environment variables beside the host's own and follows a group move", async () => {
    const { app, web } = await start(async () => {});
    await app.hosts.saveGroup({
      name: "Ops",
      settings: {
        env: [{ name: "LANG", value: "C.UTF-8" }],
        history: false,
        encoding: "windows-1252",
      },
    });
    await app.hosts.saveGroup({ name: "Dev", settings: { env: [{ name: "TZ", value: "UTC" }] } });
    const ops = app.hosts.getSnapshot().view.groups.find((g) => g.name === "Ops")!;
    const dev = app.hosts.getSnapshot().view.groups.find((g) => g.name === "Dev")!;
    await app.hosts.saveHost({ id: web, label: "web", address: "web.test", group: ops.id });
    app.hostActions.openHostTools(web, true);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    await dialog.getByText("Session", { exact: true }).click();
    const inherited = dialog.getByRole("list", { name: "Inherited environment variables" });
    const items = () =>
      inherited
        .getByRole("listitem")
        .elements()
        .map((item) => item.textContent);
    await expect.element(inherited).toBeVisible();
    expect(items()).toEqual(["Inherited from Ops: LANG=C.UTF-8"]);
    const history = picker(dialog, "Record commands in the history");
    expect(history.element().querySelector(".tm-select-value")?.textContent).toBe(
      "Inherited from Ops: Off",
    );
    const encoding = picker(dialog, "Character set");
    expect(encoding.element().querySelector(".tm-select-value")?.textContent).toBe(
      "Inherited from Ops: Western (Windows-1252, ISO-8859-1)",
    );
    const own = dialog.getByRole("textbox", { name: /^Environment variables/u });
    await own.fill("LANG=en_US.UTF-8");
    expect(items()).toEqual(["Inherited from Ops: LANG=C.UTF-8. Overridden here"]);
    await choose(picker(dialog, "Group"), dev.id);
    expect(items()).toEqual(["Inherited from Dev: TZ=UTC"]);
    expect(history.element().querySelector(".tm-select-value")?.textContent).toBe(
      "Inherit (on by default)",
    );
    await expect.element(own).toHaveValue("LANG=en_US.UTF-8");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    await expect.element(dialog.getByRole("button", { name: "Host actions" })).toBeVisible();
    expect(app.hosts.getSnapshot().view.hosts.find((h) => h.id === web)).toMatchObject({
      group: dev.id,
      settings: { env: [{ name: "LANG", value: "en_US.UTF-8" }] },
    });
  });

  it("cancels a late SSH prompt when a compact page goes back to sections", async () => {
    const reconnect = vi.fn<HostLinkClient["reconnect"]>(async () => {});
    const { app, web } = await start(async () => {}, {
      hostLinks: {
        subscribe: () => () => {},
        reconnect,
        cancel: async () => {},
        disable: async () => {},
      },
    });
    try {
      await page.viewport(639, 800);
      app.hostActions.openHostTools(web);
      const dialog = page.getByRole("dialog", { name: "Host tools" });
      await dialog.getByRole("button", { name: "Reconnect" }).click();
      const ask = reconnect.mock.calls[0]![1];
      await dialog.getByRole("button", { name: "Back", exact: true }).click();
      expect(await ask({ kind: "password", endpoint: "web" })).toEqual({ kind: "cancel" });
      expect(page.getByRole("dialog", { name: "Password for web" }).elements()).toHaveLength(0);
    } finally {
      await page.viewport(1280, 900);
    }
  });

  it("honours an explicit empty SSH key list and omits SSH identity from a Telnet summary", async () => {
    const { app, web } = await start(async () => {});
    await app.hosts.saveGroup({
      name: "Ops",
      settings: { identityFiles: ["~/.ssh/ops"], identity: "ops-key" },
    });
    const group = app.hosts.getSnapshot().view.groups[0]!.id;
    await app.hosts.saveHost({
      id: web,
      label: "web",
      address: "web.test",
      group,
      settings: { identityFiles: [] },
    });
    app.hostActions.openHostTools(web, true);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    expect(dialog.getByText("Inherited from Ops: ~/.ssh/ops").elements()).toHaveLength(0);
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    expect(
      app.hosts.getSnapshot().view.hosts.find((host) => host.id === web)?.settings.identityFiles,
    ).toEqual([]);
    await hostAction(dialog, "Edit host");
    await choose(picker(dialog, "Protocol"), "telnet");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    await expect.element(dialog.getByText("TELNET", { exact: true })).toBeVisible();
    expect(dialog.getByText("Identity", { exact: true }).elements()).toHaveLength(0);
    expect(dialog.getByText("Inherited from Ops: Saved identity").elements()).toHaveLength(0);
  });

  it("cancels both visible and late SSH prompts after the acknowledged reconnect loses its view", async () => {
    const reconnect = vi.fn<HostLinkClient["reconnect"]>(async () => {});
    const { app, web, db } = await start(async () => {}, {
      hostLinks: {
        subscribe: () => () => {},
        reconnect,
        cancel: async () => {},
        disable: async () => {},
      },
    });
    app.hostActions.openHostTools(web);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    const retry = dialog.getByRole("button", { name: "Reconnect" });
    await retry.click();
    const first = reconnect.mock.calls[0]![1];
    await choose(picker(dialog, "Target host"), db);
    expect(await first({ kind: "password", endpoint: "web" })).toEqual({ kind: "cancel" });
    await retry.click();
    const second = reconnect.mock.calls[1]![1];
    const pending = second({ kind: "password", endpoint: "db" });
    await expect.element(page.getByRole("dialog", { name: "Password for db" })).toBeVisible();
    app.hostActions.closeHostTools();
    expect(await pending).toEqual({ kind: "cancel" });
    expect(await second({ kind: "password", endpoint: "db" })).toEqual({ kind: "cancel" });
  });

  it("creates and edits a group from the host draft and restores its pending fields", async () => {
    const { app, web } = await start(async () => {});
    app.hostActions.openHostTools(web, true);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    await dialog.getByRole("textbox", { name: "Notes" }).fill("unchanged draft");
    await dialog.getByRole("button", { name: "New group" }).click();
    await dialog.getByRole("textbox", { name: "Name", exact: true }).fill("Support");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    const group = picker(dialog, "Group");
    await expectPicked(group, app.hosts.getSnapshot().view.groups[0]!.id);
    await dialog.getByRole("button", { name: "Edit group" }).click();
    await dialog.getByRole("textbox", { name: "Name", exact: true }).fill("Support team");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    await expect
      .element(dialog.getByRole("textbox", { name: "Notes" }))
      .toHaveValue("unchanged draft");
    await dialog.getByRole("button", { name: "Save", exact: true }).click();
    expect(app.hosts.getSnapshot().view.groups[0]?.name).toBe("Support team");
    expect(app.hosts.getSnapshot().view.hosts.find((h) => h.id === web)?.group).toBe(
      app.hosts.getSnapshot().view.groups[0]?.id,
    );
  });

  it.each([1280, 700])(
    "keeps Host tools geometry and its selected host across global routes at %i px",
    async (width) => {
      const { app, web } = await start(async () => {});
      try {
        await page.viewport(width, 900);
        app.hostActions.openHostTools(web);
        const dialog = page.getByRole("dialog", { name: "Host tools" });
        const nav = dialog.getByRole("navigation", { name: "Host tools sections" });
        const target = picker(dialog, "Target host");
        await expectPicked(target, web);
        await document.fonts.ready;
        await Promise.all(
          dialog
            .element()
            .getAnimations()
            .map((a) => a.finished),
        );
        expect(
          nav
            .getByRole("button")
            .elements()
            .map((button) => button.textContent),
        ).toEqual(["Hosts", "Groups", "SFTP", "Keys & vaults", "Tunnels", "Terminal tools"]);
        const bounds = () =>
          [dialog, nav].map((loc) => loc.element().getBoundingClientRect().toJSON());
        const initial = bounds();
        await nav.getByRole("button", { name: "Groups" }).click();
        await expect.element(dialog.getByText("All hosts", { exact: true })).toBeVisible();
        await expect.element(dialog.getByText("No groups yet.")).toBeVisible();
        await expect.element(target).not.toBeInTheDocument();
        expect(bounds()).toEqual(initial);
        await nav.getByRole("button", { name: "Keys & vaults" }).click();
        await expect.element(dialog.getByText("This computer", { exact: true })).toBeVisible();
        await expect.element(target).not.toBeInTheDocument();
        expect(bounds()).toEqual(initial);
        await nav.getByRole("button", { name: "Hosts", exact: true }).click();
        await expectPicked(target, web);
        expect(bounds()).toEqual(initial);
      } finally {
        await page.viewport(1280, 900);
      }
    },
  );

  it("navigates the section stack on a narrow or short screen", async () => {
    const { app } = await start(async () => {});
    app.hostActions.openHostTools(null);
    const dialog = page.getByRole("dialog", { name: "Host tools" });
    const nav = dialog.getByRole("navigation", { name: "Host tools sections" });
    try {
      await page.viewport(639, 800);
      await nav.getByRole("button", { name: "Hosts", exact: true }).click();
      await hostAction(dialog, "Add host");
      await expect.element(dialog.getByRole("heading", { name: "Add host" })).toBeVisible();
      await dialog.getByRole("button", { name: "Back", exact: true }).click();
      await expect
        .element(dialog.getByRole("region", { name: "Hosts", exact: true }))
        .toBeVisible();
      await userEvent.keyboard("{Escape}");
      await expect.element(nav).toBeVisible();
      for (const [width, height] of [
        [639, 800],
        [900, 559],
      ] as const) {
        await page.viewport(width, height);
        if (width === 900) await dialog.getByRole("button", { name: "Back", exact: true }).click();
        await expect.element(nav).toBeVisible();
        await nav.getByRole("button", { name: "Tunnels" }).click();
        await expect.element(dialog.getByRole("region", { name: "Tunnels" })).toBeVisible();
        expect(dialog.element().getBoundingClientRect().width).toBe(width);
      }
      // Dialogs sit below the window bar, so the wide layout needs its height on top.
      const bar = document.querySelector(".tm-scrim")!.getBoundingClientRect().top;
      await page.viewport(640, 560 + Math.ceil(bar));
      await expect.element(nav).toBeVisible();
      await expect.element(dialog.getByRole("region", { name: "Tunnels" })).toBeVisible();
    } finally {
      await page.viewport(1280, 900);
    }
  });

  it("opens no editor for a host that is not saved", async () => {
    const { app } = await start(async () => {});
    const before = app.getState().sidebar;
    app.hostActions.openHostTools("gone");
    expect(app.getState().hostTools).toBeUndefined();
    expect(app.getState().sidebar).toBe(before);
    expect(page.getByRole("dialog", { name: "Host tools" }).elements()).toHaveLength(0);
  });
});
