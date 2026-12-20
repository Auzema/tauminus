// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Workbench } from "@/app/workbench.ts";
import { fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeLayout } from "@/ipc/fake-layout.ts";
import { type FakeFolder, type FakeProjects, fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import type { ProjectView, ProjectsClient } from "@/ipc/index.ts";

import { HostsPanel } from "./HostsPanel.tsx";
import { ProjectDialog, type ProjectDialogMode, TELNET_NO_FOLDERS } from "./ProjectDialog.tsx";
import { CHECK_DELAY_MS } from "./project-dialog.ts";
import { hostKey } from "./tree-state.ts";

/** A folder the system dialog answers with when the test says so. */
function later() {
  const settle: { resolve?: (path: string | null) => void } = {};
  const promise = new Promise<string | null>((done) => {
    settle.resolve = done;
  });
  return { promise, resolve: (path: string | null) => settle.resolve?.(path) };
}

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
  localStorage.removeItem("e2e.tauminus.workspace");
});

interface Options {
  /** More folders, on This computer (`null`) or on web (`"web"`). */
  folders?: (web: string) => FakeFolder[];
  /** web writes Windows paths. */
  windows?: boolean;
  localWindows?: boolean;
  /** web's account is unknown (it runs no commands): its listings mark no folder. */
  blind?: boolean;
  /** web cannot be reached. */
  down?: boolean;
  /** web's login asks for a password. */
  password?: boolean;
  /** A second saved host, db, that cannot be reached and whose login asks for a password. */
  second?: boolean;
  /** Collects the folder each local shell starts in. */
  started?: (string | null)[];
  /** Wraps the projects client, such as to hold its answers. */
  wrap?: (client: ProjectsClient) => ProjectsClient;
  /** Counts each session close. */
  closes?: { count: number };
}

interface Setup {
  app: Workbench;
  projects: FakeProjects;
  web: string;
  telnet: string;
  /** The second host, when asked for. */
  db: string;
  api: ProjectView;
}

/** This computer at /home/me, host web with project api at /srv/api, and a Telnet host. */
async function setup(options: Options = {}): Promise<Setup> {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "web", address: "web.test", tags: [] });
  await hosts.saveHost({ label: "switch", address: "switch.test", tags: [], protocol: "telnet" });
  const listed = (await hosts.list()).hosts;
  const web = listed.find((h) => h.label === "web")?.id ?? "";
  const telnet = listed.find((h) => h.label === "switch")?.id ?? "";
  if (options.second) await hosts.saveHost({ label: "db", address: "db.test", tags: [] });
  const second = options.second
    ? ((await hosts.list()).hosts.find((h) => h.label === "db")?.id ?? "")
    : "";
  const root = options.windows ? "C:\\Srv" : "/srv";
  const projects = fakeProjects({
    home: options.localWindows ? "C:\\Users\\demo" : "/home/me",
    localWindows: options.localWindows ?? false,
    folders: [
      { host: null, path: "/home/me" },
      { host: null, path: "/home/me/code/app" },
      { host: null, path: "/home/me/code/web" },
      { host: web, path: options.windows ? "C:\\Srv\\api" : "/srv/api" },
      { host: web, path: options.windows ? "C:\\Srv\\App" : "/srv/app" },
      ...(options.folders?.(web) ?? []),
    ],
    hosts: () => (second ? [web, telnet, second] : [web, telnet]),
    homes: { [web]: root, ...(second && { [second]: root }) },
    ...(options.windows && { windowsHosts: [web] }),
    ...(options.blind && { blindHosts: [web] }),
  });
  const started = options.started;
  const { added: api } = await projects.add({
    host: web,
    path: options.windows ? "C:\\Srv\\api" : "/srv/api",
    name: "api",
  });
  if (options.down) projects.setReachable(web, false);
  if (options.password) projects.requirePassword(web);
  if (second) {
    projects.setReachable(second, false);
    projects.requirePassword(second);
  }
  const over = fakeSessionsOver(projects);
  const sessions: typeof over = started
    ? {
        ...over,
        async open(spec, size, events) {
          if (spec.kind === "local") started.push(projects.shellFolder(spec.project));
          return over.open(spec, size, events);
        },
      }
    : over;
  const closes = options.closes;
  const app = new Workbench({
    sessions: closes
      ? {
          ...sessions,
          async open(spec, size, events) {
            const session = await sessions.open(spec, size, events);
            const close = session.close.bind(session);
            session.close = async () => {
              closes.count += 1;
              await close();
            };
            return session;
          },
        }
      : sessions,
    projects: options.wrap ? options.wrap(projects) : projects,
    hosts,
    layout: fakeLayout(),
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(app);
  await app.hosts.load();
  await app.savedWorkspaces.restoreWorkspace(fakeWorkspace());
  await Promise.all([app.projects.load(), app.tree.load()]);
  return { app, projects, web, telnet, db: second, api };
}

/** A promise that settles when `open` is called. */
function gated(): { promise: Promise<void>; resolve: () => void } {
  let done: (() => void) | undefined;
  const promise = new Promise<void>((settle) => {
    done = settle;
  });
  return { promise, resolve: () => done?.() };
}

async function open(app: Workbench, mode: ProjectDialogMode, closed: string[] = []) {
  return render(<ProjectDialog shell={app} mode={mode} onClose={() => closed.push("closed")} />);
}

const pathField = () => page.getByRole("textbox", { name: "Folder" });
const nameField = () => page.getByRole("textbox", { name: "Name" });
const folders = (path: string) => page.getByRole("listbox", { name: `Folders in ${path}` });
const option = (name: string) => page.getByRole("option", { name, exact: true });
const add = () => page.getByRole("button", { name: "Add project", exact: true });

/** Holds the check of the row picked, which Windows asks before it picks. */
function holdRowCheck() {
  const waiting: (() => void)[] = [];
  return {
    waiting,
    wrap: (client: ProjectsClient): ProjectsClient => ({
      ...client,
      checkPath: async (target, text) => {
        const view = await client.checkPath(target, text);
        if (target.kind !== "host" || text !== "C:\\Srv\\App" || waiting.length > 0) {
          return view;
        }
        return new Promise<typeof view>((resolve) => waiting.push(() => resolve(view)));
      },
    }),
  };
}

const blindSetup = () =>
  setup({
    blind: true,
    folders: (host) => [{ host, path: "/srv/locked", problem: "unreadable" }],
  });
const nothingMoved = async (projects: FakeProjects) => {
  await expect.element(folders("/srv")).toBeVisible();
  await expect.element(pathField()).toHaveValue("");
  expect(projects.browsed().filter((b) => b.includes("locked"))).toEqual([]);
};

/** Inside /srv/app, with its parent /srv no longer readable. */
const insideWithLockedParent = async () => {
  const made = await setup({ blind: true });
  await open(made.app, { kind: "add", host: made.web });
  await expect.element(folders("/srv")).toBeVisible();
  await option("app").dblClick();
  await expect.element(folders("/srv/app")).toBeVisible();
  await expect.element(pathField()).toHaveValue("/srv/app");
  made.projects.setFolder({ host: made.web, path: "/srv", problem: "unreadable" });
  return made;
};
const stayed = async (projects: FakeProjects, web: string) => {
  await expect.element(page.getByRole("alert").or(page.getByText(/^Cannot open /u))).toBeVisible();
  await expect.element(folders("/srv/app")).toBeVisible();
  await expect.element(pathField()).toHaveValue("/srv/app");
  // The parent was listed once, when the dialog opened, and not again.
  expect(projects.browsed().filter((b) => b === `${web}:/srv`)).toHaveLength(1);
};

/** Holds the first check of `path`, the field's after typing it, until released. */
function holdFieldCheck(path: string) {
  let calls = 0;
  const waiting: (() => void)[] = [];
  return {
    calls: () => calls,
    release: () => waiting.splice(0).forEach((release) => release()),
    wrap: (client: ProjectsClient): ProjectsClient => ({
      ...client,
      checkPath: async (target, text) => {
        const view = await client.checkPath(target, text);
        if (text !== path) return view;
        calls += 1;
        if (calls !== 1) return view;
        return new Promise<typeof view>((resolve) => waiting.push(() => resolve(view)));
      },
    }),
  };
}

describe("ProjectDialog", () => {
  it("names a project after the folder it picks, and keeps a name the user typed", async () => {
    const { app, web } = await setup({
      folders: (host) => [
        { host, path: "/srv/code/app" },
        { host, path: "/srv/code/web" },
      ],
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await option("code").dblClick();
    await option("app").click();
    await expect.element(pathField()).toHaveValue("/srv/code/app");
    await expect.element(nameField()).toHaveValue("app");
    await nameField().fill("Shop");
    await option("web").click();
    await expect.element(pathField()).toHaveValue("/srv/code/web");
    await expect.element(nameField()).toHaveValue("Shop");
  });

  it("names a project on a Windows host after its last folder", async () => {
    const { app, web } = await setup({ windows: true });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("C:\\Srv")).toBeVisible();
    await option("App").click();
    await expect.element(pathField()).toHaveValue("C:\\Srv\\App");
    await expect.element(nameField()).toHaveValue("App");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on web and readable");
  });

  it("shows each path error at the path field, with Open it for a folder in use", async () => {
    const { app, web, api } = await setup();
    const closed: string[] = [];
    await open(app, { kind: "add", host: web }, closed);
    await expect.element(folders("/srv")).toBeVisible();
    await pathField().fill("/srv/nope");
    await expect.element(pathField()).toHaveAccessibleDescription("the folder does not exist");
    await pathField().fill("srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Use a full path such as /srv/app");
    await pathField().fill("");
    await expect.element(pathField()).toHaveAccessibleDescription("Enter a folder path");
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await pathField().fill("/srv/api/");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("api already uses this folder on web. Open it");
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await page.getByRole("button", { name: "Open it" }).click();
    expect(closed).toEqual(["closed"]);
    expect(app.getState().pickedProject).toBe(api.id);
    expect(app.tree.getSnapshot().isOpen(hostKey(web))).toBe(true);
  });

  it("says a host that is not connected cannot be checked or browsed, and reconnects", async () => {
    const { app, web, projects } = await setup({ down: true });
    await open(app, { kind: "add", host: web });
    const reconnect = page.getByRole("button", { name: "Reconnect" });
    await expect.element(reconnect).toBeVisible();
    await expect
      .element(page.getByText(/^Cannot browse folders on web: /u))
      .toHaveAttribute("role", "alert");
    await pathField().fill("/srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected \(/u);
    projects.setReachable(web, true);
    await reconnect.click();
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(option("app")).toBeVisible();
  });

  it("reconnects a host whose login asks for a password, then lists and checks again", async () => {
    const { app, web, projects } = await setup({ password: true });
    await open(app, { kind: "add", host: web });
    await expect
      .element(page.getByText(/^Cannot browse folders on web: /u))
      .toHaveAttribute("role", "alert");
    await pathField().fill("/srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected/u);
    // Browsing and checking never asked: only Reconnect does.
    expect(projects.prompts()).toHaveLength(0);

    await page.getByRole("button", { name: "Reconnect" }).click();
    const password = page.getByLabelText("Password", { exact: true });
    await expect.element(password).toBeVisible();
    await userEvent.keyboard("{Escape}");
    await expect
      .element(page.getByText("Cannot browse folders on web: the login was cancelled"))
      .toBeVisible();
    await expect.element(page.getByRole("dialog", { name: "Add project" })).toBeVisible();

    await page.getByRole("button", { name: "Reconnect" }).click();
    await password.fill("secret");
    await userEvent.keyboard("{Enter}");
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(option("app")).toBeVisible();
    expect(projects.prompts()).toEqual([
      { kind: "password", endpoint: `ops@${web}` },
      { kind: "password", endpoint: `ops@${web}` },
    ]);
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on web and readable");
  });

  it.each(["light", "dark"])(
    "keeps picker geometry through recovery and Browse in %s",
    async (theme) => {
      const root = document.documentElement;
      const original = root.className;
      let frame = 0;
      await page.viewport(1080, 720);
      try {
        root.classList.remove("light", "dark");
        root.classList.add(theme);
        const gate = later();
        const { app, web, projects } = await setup({
          wrap: (client) => ({
            ...client,
            browse: async (host, path) => {
              await gate.promise;
              return client.browse(host, path);
            },
          }),
        });
        projects.setSlow(web, true);
        await open(app, { kind: "add", host: web });
        await expect.element(page.getByText(/^Loading folders/u)).toBeVisible();
        const dialog = page.getByRole("dialog", { name: "Add project" }).element();
        await document.fonts.ready;
        await Promise.all(dialog.getAnimations().map((animation) => animation.finished));
        const body = dialog.querySelector(".tm-dialog-body")!;
        const picker = dialog.querySelector(".tm-folder-picker")!;
        const footer = dialog.querySelector(".tm-dialog-foot")!;
        const bounds = () => ({
          dialog: dialog.getBoundingClientRect().toJSON(),
          footer: footer.getBoundingClientRect().toJSON(),
          picker: picker.getBoundingClientRect().toJSON(),
          field: pathField().element().getBoundingClientRect().toJSON(),
        });
        const initial = bounds();
        expect(initial.dialog).toMatchObject({ width: 588, height: 625 });
        expect(initial.picker).toMatchObject({ width: 540, height: 204 });
        const changed = new Set<string>();
        const sample = () => {
          const current = bounds();
          if (JSON.stringify(current) !== JSON.stringify(initial))
            changed.add(JSON.stringify(current));
          for (const el of [dialog, body, picker, footer]) {
            if (el.scrollHeight > el.clientHeight || el.scrollWidth > el.clientWidth) {
              changed.add(el.className);
            }
          }
          frame = requestAnimationFrame(sample);
        };
        sample();
        await pathField().fill("/srv/app");
        await nameField().fill("My project");
        gate.resolve(null);
        await expect.element(page.getByText(/^Cannot list folders on web:/u)).toBeVisible();
        expect(bounds()).toEqual(initial);
        await expect.element(pathField()).toHaveValue("/srv/app");
        projects.setSlow(web, false);
        await page.getByRole("button", { name: "Try again" }).click();
        await expect.element(folders("/srv")).toBeVisible();
        await expect.element(pathField()).toHaveValue("/srv/app");
        expect(bounds()).toEqual(initial);
        await expect.element(nameField()).toHaveValue("My project");
        await option("app").dblClick();
        await expect.element(page.getByText(/^No folders inside/u)).toBeVisible();
        expect(bounds()).toEqual(initial);
        await page.getByRole("button", { name: "Host" }).click();
        await page.getByRole("option", { name: "This computer" }).click();
        const browse = page.getByRole("button", { name: /^Browse/u });
        await expect.element(browse).toBeVisible();
        expect(bounds()).toEqual(initial);
        projects.setLocalChoice("/home/me/code/app");
        await browse.click();
        await expect.element(pathField()).toHaveValue("/home/me/code/app");
        expect(bounds()).toEqual(initial);
        projects.setLocalChoice(null);
        await browse.click();
        await expect.poll(() => projects.localChoices().length).toBe(2);
        await expect.element(browse).toBeEnabled();
        await expect.element(pathField()).toHaveValue("/home/me/code/app");
        await new Promise(requestAnimationFrame);
        expect(bounds()).toEqual(initial);
        expect([...changed]).toEqual([]);
      } finally {
        cancelAnimationFrame(frame);
        root.className = original;
        await page.viewport(1200, 760);
      }
    },
  );

  it("calls a slow host slow, offers Try again, and never Reconnect", async () => {
    const { app, web, projects } = await setup();
    projects.setSlow(web, true);
    await open(app, { kind: "add", host: web });
    await expect
      .element(page.getByText("Cannot list folders on web: the host did not answer in time"))
      .toHaveAttribute("role", "alert");
    await expect.element(page.getByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
    await pathField().fill("/srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(
        "Cannot check the folder: web did not answer in time. Edit the path to try again",
      );
    projects.setSlow(web, false);
    await page.getByRole("button", { name: "Try again" }).click();
    await expect.element(folders("/srv")).toBeVisible();
  });

  it("keeps a path typed while a folder was still opening", async () => {
    const held = new Map<string, () => void>();
    const { app, web } = await setup({
      folders: (host) => [
        { host, path: "/srv/code/app" },
        { host, path: "/srv/code/web" },
      ],
      wrap: (client) => ({
        ...client,
        browse: async (host, path) => {
          const view = await client.browse(host, path);
          if (path === null) return view;
          return new Promise<typeof view>((resolve) => held.set(path, () => resolve(view)));
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await option("code").dblClick();
    await expect.poll(() => held.size).toBe(1);
    await pathField().fill("/srv/code/web");
    held.get("/srv/code")?.();
    await expect.element(folders("/srv/code")).toBeVisible();
    await expect.element(pathField()).toHaveValue("/srv/code/web");
    // Focus stays where the user typed, past the frame a row would take it.
    await new Promise((resolve) => requestAnimationFrame(() => setTimeout(resolve, 50)));
    await expect.element(pathField()).toHaveFocus();
    // Opening from the keyboard with focus still in the list keeps it there.
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => held.has("/srv/code/app")).toBe(true);
    held.get("/srv/code/app")?.();
    await expect.element(folders("/srv/code/app")).toBeVisible();
    await expect.element(option("This folder")).toHaveFocus();
    await expect.element(pathField()).toHaveValue("/srv/code/app");
  });

  it("keeps the next keyboard choice when a frame lands after going up a folder", async () => {
    const { app, web } = await setup({ folders: (host) => [{ host, path: "/srv/code/app" }] });
    await open(app, { kind: "add", host: web });
    await option("code").dblClick();
    await expect.element(folders("/srv/code")).toBeVisible();
    await option("app").dblClick();
    await expect.element(folders("/srv/code/app")).toBeVisible();
    await expect.element(option("This folder")).toHaveFocus();

    vi.useFakeTimers({ toFake: ["requestAnimationFrame", "cancelAnimationFrame"] });
    try {
      await userEvent.keyboard("{Backspace}");
      await expect.element(folders("/srv/code")).toBeVisible();
      await userEvent.keyboard("{ArrowDown}");
      await expect.element(option("app")).toHaveFocus();
      vi.advanceTimersToNextFrame();
      expect(document.activeElement).toBe(option("app").element());
      await userEvent.keyboard(" ");
      await expect.element(pathField()).toHaveValue("/srv/code/app");
    } finally {
      vi.useRealTimers();
    }
  });

  it("names the project that uses the opened folder on its This folder row", async () => {
    const { app, web } = await setup();
    await open(app, { kind: "add", host: web });
    await option("api").dblClick();
    await expect.element(folders("/srv/api")).toBeVisible();
    await expect
      .element(option("This folder"))
      .toHaveAccessibleDescription("/srv/api (Project api)");
    await page.getByRole("button", { name: "Up one folder" }).click();
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(option("This folder")).toHaveAccessibleDescription("/srv");
  });

  it("shows hidden characters in a folder name as text", async () => {
    const { app, web } = await setup({
      folders: (host) => [{ host, path: "/srv/invoice\u202Etxt.exe" }],
    });
    await open(app, { kind: "add", host: web });
    const row = option("invoice\\u{202E}txt.exe");
    await expect.element(row).toBeVisible();
    expect(row.element().textContent).not.toContain("\u202E");
  });

  it("counts the links a listing did not follow", async () => {
    const { app, projects, web } = await setup();
    projects.setLinksSkipped(web, "/srv", 3);
    await open(app, { kind: "add", host: web });
    await expect
      .element(page.getByText("3 links were not followed. Type the path to use one."))
      .toBeVisible();
  });

  it("picks on click or Space, opens on double click or Enter, and goes up on Backspace", async () => {
    const { app, projects, web } = await setup({
      folders: (host) => [{ host, path: "/srv/code/app" }],
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(pathField()).toHaveFocus();
    await option("code").click();
    await expect.element(pathField()).toHaveValue("/srv/code");
    await expect.element(option("code")).toHaveAttribute("aria-selected", "true");
    await option("code").dblClick();
    await expect.element(folders("/srv/code")).toBeVisible();
    await expect.element(pathField()).toHaveValue("/srv/code");
    await expect.element(option("This folder")).toHaveFocus();
    await userEvent.keyboard("{ArrowDown}");
    await expect.element(option("app")).toHaveFocus();
    await userEvent.keyboard(" ");
    await expect.element(pathField()).toHaveValue("/srv/code/app");
    await userEvent.keyboard("{Enter}");
    await expect.element(folders("/srv/code/app")).toBeVisible();
    await expect
      .element(page.getByText("No folders inside. Choose This folder, or go up."))
      .toBeVisible();
    await userEvent.keyboard("{Backspace}");
    await expect.element(folders("/srv/code")).toBeVisible();
    await userEvent.keyboard("{Backspace}");
    await expect.element(folders("/srv")).toBeVisible();
    await page.getByRole("button", { name: "Up one folder" }).click();
    await expect.element(folders("/")).toBeVisible();
    expect(projects.browsed()).toEqual([
      `${web}:/srv`,
      `${web}:/srv/code`,
      `${web}:/srv/code/app`,
      `${web}:/srv/code`,
      `${web}:/srv`,
      `${web}:/`,
    ]);
  });

  it("will not pick or open a denied folder, and says why", async () => {
    const { app, projects, web } = await setup({
      folders: (host) => [{ host, path: "/srv/locked", problem: "unreadable" }],
    });
    await open(app, { kind: "add", host: web });
    const locked = option("locked");
    // A saved host's listing only hints; picking the row asks the host, which refuses.
    await locked.click();
    await expect.element(locked).toHaveAttribute("aria-disabled", "true");
    await expect.element(locked).toHaveAccessibleDescription(/cannot be read/u);
    // Forced: the pointer still reaches a row marked disabled.
    await locked.click({ force: true });
    await locked.dblClick({ force: true });
    await expect.element(pathField()).toHaveValue("");
    locked.element().focus();
    await userEvent.keyboard("{Enter}");
    await userEvent.keyboard(" ");
    await expect.element(pathField()).toHaveValue("");
    expect(projects.browsed()).toEqual([`${web}:/srv`]);
  });

  it("asks a Windows host to open a folder before picking it, and marks one it refuses", async () => {
    const { app, web } = await setup({
      windows: true,
      folders: (host) => [{ host, path: "C:\\Srv\\Locked", problem: "unreadable" }],
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("C:\\Srv")).toBeVisible();
    // The listing of a Windows host marks nothing, so the row looks usable.
    const locked = option("Locked");
    await expect.element(locked).not.toHaveAttribute("aria-disabled");
    await option("App").click();
    await expect.element(pathField()).toHaveValue("C:\\Srv\\App");
    // Picking it opens it first: refused, the row shows the lock and the
    // reason, and the path field keeps the folder picked before.
    await locked.click();
    await expect.element(locked).toHaveAttribute("aria-disabled", "true");
    await expect.element(locked).toHaveAccessibleDescription("the folder cannot be read");
    await expect.element(pathField()).toHaveValue("C:\\Srv\\App");
    // The row stays out of reach of the keyboard and a double click too.
    await locked.dblClick({ force: true });
    await expect.element(pathField()).toHaveValue("C:\\Srv\\App");
  });

  it("marks a Windows folder that belongs to a project and became unreadable, and keeps Open it for an open one", async () => {
    const { app, web, projects } = await setup({
      windows: true,
      folders: (host) => [{ host, path: "C:\\Srv\\Locked", problem: "unreadable" }],
    });
    // Two projects whose folders the listing shows unmarked.
    projects.setFolder({ host: web, path: "C:\\Srv\\Locked" });
    await projects.add({ host: web, path: "C:\\Srv\\Locked", name: "locked" });
    projects.setFolder({ host: web, path: "C:\\Srv\\Locked", problem: "unreadable" });
    await projects.add({ host: web, path: "C:\\Srv\\App", name: "app" });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("C:\\Srv")).toBeVisible();
    // In use and open: the folder is picked and Open it is offered.
    await option("App").click();
    await expect.element(pathField()).toHaveValue("C:\\Srv\\App");
    await expect.element(page.getByRole("button", { name: "Open it" })).toBeVisible();
    // In use and unreadable: the check says so before the row is picked.
    const locked = option("Locked");
    await locked.click();
    await expect.element(locked).toHaveAttribute("aria-disabled", "true");
    await expect.element(locked).toHaveAccessibleDescription("the folder cannot be read");
    await expect.element(pathField()).toHaveValue("C:\\Srv\\App");
  });

  describe("a row check that is still out when the user moves on", () => {
    it("keeps a path typed meanwhile", async () => {
      const hold = holdRowCheck();
      const { app, web } = await setup({ windows: true, wrap: hold.wrap });
      await open(app, { kind: "add", host: web });
      await expect.element(folders("C:\\Srv")).toBeVisible();
      await option("App").click();
      await expect.poll(() => hold.waiting.length).toBe(1);
      await pathField().fill("C:\\Srv\\Typed");
      hold.waiting[0]?.();
      await new Promise((resolve) => setTimeout(resolve, 100));
      await expect.element(pathField()).toHaveValue("C:\\Srv\\Typed");
    });

    it("keeps This folder picked meanwhile", async () => {
      const hold = holdRowCheck();
      const { app, web } = await setup({ windows: true, wrap: hold.wrap });
      await open(app, { kind: "add", host: web });
      await expect.element(folders("C:\\Srv")).toBeVisible();
      await option("App").click();
      await expect.poll(() => hold.waiting.length).toBe(1);
      await option("This folder").click();
      await expect.element(pathField()).toHaveValue("C:\\Srv");
      hold.waiting[0]?.();
      await new Promise((resolve) => setTimeout(resolve, 100));
      await expect.element(pathField()).toHaveValue("C:\\Srv");
    });

    it("keeps the folder opened meanwhile", async () => {
      const hold = holdRowCheck();
      const { app, web } = await setup({ windows: true, wrap: hold.wrap });
      await open(app, { kind: "add", host: web });
      await expect.element(folders("C:\\Srv")).toBeVisible();
      await option("App").click();
      await expect.poll(() => hold.waiting.length).toBe(1);
      // From the keyboard: a click would pick a row and end the check itself.
      option("api").element().focus();
      await userEvent.keyboard("{Enter}");
      await expect.element(folders("C:\\Srv\\api")).toBeVisible();
      await expect.element(pathField()).toHaveValue("C:\\Srv\\api");
      hold.waiting[0]?.();
      await new Promise((resolve) => setTimeout(resolve, 100));
      await expect.element(pathField()).toHaveValue("C:\\Srv\\api");
    });

    it("does not reach the dialog of another host", async () => {
      const hold = holdRowCheck();
      const { app, web } = await setup({ windows: true, wrap: hold.wrap });
      await open(app, { kind: "add", host: web });
      await expect.element(folders("C:\\Srv")).toBeVisible();
      await option("App").click();
      await expect.poll(() => hold.waiting.length).toBe(1);
      await page.getByRole("button", { name: "Host" }).click();
      await page.getByRole("option", { name: "This computer" }).click();
      await expect.element(page.getByRole("button", { name: "Browse…" })).toBeVisible();
      hold.waiting[0]?.();
      await new Promise((resolve) => setTimeout(resolve, 100));
      // Nothing was picked on this computer: the other host's folder did not arrive.
      await expect.element(pathField()).toHaveValue("");
    });
  });

  it("offers Reconnect when the path check finds a listed host disconnected", async () => {
    const { app, web, projects } = await setup();
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(option("app")).toBeVisible();
    // The host drops after its folders loaded. The listing is not asked
    // again: only the path check notices.
    projects.setReachable(web, false);
    await pathField().fill("/srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected \(/u);
    const reconnect = page.getByRole("button", { name: "Reconnect" });
    await expect.element(reconnect).toBeVisible();
    // The old listing gives way to it.
    await expect.element(option("app")).not.toBeInTheDocument();
    projects.setReachable(web, true);
    await reconnect.click();
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(option("app")).toBeVisible();
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on web and readable");
  });

  it("asks a POSIX host whose account is unknown before picking a child, and marks one it refuses", async () => {
    const { app, web } = await setup({
      blind: true,
      folders: (host) => [{ host, path: "/srv/locked", problem: "unreadable" }],
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    // The listing could not say, so the row looks usable.
    const locked = option("locked");
    await expect.element(locked).not.toHaveAttribute("aria-disabled");
    await locked.click();
    await expect.element(locked).toHaveAttribute("aria-disabled", "true");
    await expect.element(locked).toHaveAccessibleDescription("the folder cannot be read");
    await expect.element(pathField()).toHaveValue("");
    // A folder that opens is picked as before.
    await option("app").click();
    await expect.element(pathField()).toHaveValue("/srv/app");
  });

  it("asks again when a folder picked before became unreadable", async () => {
    const { app, web, projects } = await setup({ windows: true });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("C:\\Srv")).toBeVisible();
    const row = option("App");
    await row.click();
    await expect.element(pathField()).toHaveValue("C:\\Srv\\App");
    // It loses its permissions after the first pick; the second pick asks again.
    projects.setFolder({ host: web, path: "C:\\Srv\\App", problem: "unreadable" });
    await option("This folder").click();
    await expect.element(pathField()).toHaveValue("C:\\Srv");
    await row.click();
    await expect.element(row).toHaveAttribute("aria-disabled", "true");
    await expect.element(row).toHaveAccessibleDescription("the folder cannot be read");
    await expect.element(pathField()).toHaveValue("C:\\Srv");
  });

  it("offers Reconnect for another project's path in Change path once the host dropped", async () => {
    const { app, web, projects, api } = await setup();
    await projects.add({ host: web, path: "/srv/app", name: "app" });
    await open(app, { kind: "path", project: api });
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(option("app")).toBeVisible();
    projects.setReachable(web, false);
    await pathField().fill("/srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected \(/u);
    const reconnect = page.getByRole("button", { name: "Reconnect" });
    await expect.element(reconnect).toBeVisible();
    // The stale listing gives way, and Open it is not offered for a folder
    // that could not be checked.
    await expect.element(option("app")).not.toBeInTheDocument();
    await expect.element(page.getByRole("button", { name: "Open it" })).not.toBeInTheDocument();
    projects.setReachable(web, true);
    await reconnect.click();
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(page.getByRole("button", { name: "Open it" })).toBeVisible();
  });

  it("replaces the field's verdict when the same row is picked again after the host dropped", async () => {
    const { app, web, projects } = await setup();
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await option("app").click();
    await expect.element(pathField()).toHaveValue("/srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on web and readable");
    await expect.element(add()).not.toHaveAttribute("aria-disabled");
    // The host drops. The same text is picked again, and its fresh answer
    // replaces the field's older one.
    projects.setReachable(web, false);
    await option("app").click();
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected \(/u);
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await expect.element(page.getByRole("button", { name: "Reconnect" })).toBeVisible();
  });

  describe("a folder that cannot be opened changes nothing, whichever way it is reached", () => {
    it("with Enter", async () => {
      const { app, web, projects } = await blindSetup();
      await open(app, { kind: "add", host: web });
      await expect.element(folders("/srv")).toBeVisible();
      const locked = option("locked");
      locked.element().focus();
      await userEvent.keyboard("{Enter}");
      await expect.element(locked).toHaveAttribute("aria-disabled", "true");
      await expect.element(locked).toHaveAccessibleDescription("the folder cannot be read");
      await nothingMoved(projects);
    });

    it("with a double click", async () => {
      const { app, web, projects } = await blindSetup();
      await open(app, { kind: "add", host: web });
      await expect.element(folders("/srv")).toBeVisible();
      const locked = option("locked");
      await locked.dblClick({ force: true });
      await expect.element(locked).toHaveAttribute("aria-disabled", "true");
      await nothingMoved(projects);
    });

    it("with Backspace to a parent", async () => {
      const { projects, web } = await insideWithLockedParent();
      page.getByRole("option", { name: "This folder" }).element().focus();
      await userEvent.keyboard("{Backspace}");
      await stayed(projects, web);
      await expect.element(pathField()).toHaveValue("/srv/app");
    });

    it("with Up one folder", async () => {
      const { projects, web } = await insideWithLockedParent();
      await page.getByRole("button", { name: "Up one folder" }).click();
      await stayed(projects, web);
      await expect.element(pathField()).toHaveValue("/srv/app");
    });

    it("with a breadcrumb", async () => {
      const { projects, web } = await insideWithLockedParent();
      await page
        .getByRole("navigation", { name: "Folder path" })
        .getByRole("button", { name: "srv" })
        .click();
      await stayed(projects, web);
      await expect.element(pathField()).toHaveValue("/srv/app");
    });
  });

  it("keeps the newest verdict when an older field check lands after a newer row check", async () => {
    const hold = holdFieldCheck("/srv/app");
    const { app, web, projects } = await setup({ wrap: hold.wrap });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    // The field's own check of the typed path starts, and is held.
    await pathField().fill("/srv/app");
    await expect.poll(() => hold.calls()).toBe(1);
    projects.setReachable(web, false);
    // The row's newer check finds the host gone.
    await option("app").click();
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected \(/u);
    // The older answer, that it was readable, lands last and is dropped.
    hold.release();
    await new Promise((resolve) => setTimeout(resolve, 100));
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected \(/u);
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await expect.element(page.getByRole("button", { name: "Reconnect" })).toBeVisible();
  });

  it("replaces the field's success with a refusal for the same path", async () => {
    const { app, web, projects } = await setup();
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    const row = option("app");
    await row.click();
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on web and readable");
    // The field's own check has run and agreed, so only the row's refusal can change it.
    await new Promise((resolve) => setTimeout(resolve, 600));
    projects.setFolder({ host: web, path: "/srv/app", problem: "unreadable" });
    await row.click();
    await expect.element(row).toHaveAttribute("aria-disabled", "true");
    await expect.element(pathField()).toHaveAccessibleDescription(/cannot be read/u);
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
  });

  it("selects a folder opened from the keyboard only once it listed", async () => {
    const held = new Map<string, () => void>();
    const { app, web } = await setup({
      wrap: (client) => ({
        ...client,
        browse: async (host, path) => {
          const view = await client.browse(host, path);
          if (path !== "/srv/app") return view;
          return new Promise<typeof view>((resolve) => held.set(path, () => resolve(view)));
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => held.size).toBe(1);
    // Nothing is selected while the folder is still opening, and a path
    // typed meanwhile is kept when it lands.
    await expect.element(pathField()).toHaveValue("");
    await pathField().fill("/srv/typed");
    held.get("/srv/app")?.();
    await expect.element(folders("/srv/app")).toBeVisible();
    await expect.element(pathField()).toHaveValue("/srv/typed");
  });

  it("keeps a row picked later when an earlier navigation lists late", async () => {
    const held = new Map<string, () => void>();
    const { app, web } = await setup({
      wrap: (client) => ({
        ...client,
        browse: async (host, path) => {
          const view = await client.browse(host, path);
          if (path !== "/srv/app") return view;
          return new Promise<typeof view>((resolve) => held.set(path, () => resolve(view)));
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    // Enter on A starts its listing, which is held.
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => held.size).toBe(1);
    // The user clicks B meanwhile; B is selected.
    await option("api").click();
    await expect.element(pathField()).toHaveValue("/srv/api");
    // A's listing lands afterwards and does not replace B.
    held.get("/srv/app")?.();
    await expect.element(folders("/srv/app")).toBeVisible();
    await expect.element(pathField()).toHaveValue("/srv/api");
  });

  it("does not accept the answer of an earlier edit after returning to the same text", async () => {
    const hold = holdFieldCheck("/srv/app");
    const { app, web } = await setup({ wrap: hold.wrap });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await pathField().fill("/srv/app");
    await expect.poll(() => hold.calls()).toBe(1);
    // Away and back to the same text, before the new check starts.
    await pathField().fill("/srv/other");
    await pathField().fill("/srv/app");
    hold.release();
    // Long enough for the old answer to land, short of the new check.
    await new Promise((resolve) => setTimeout(resolve, 100));
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await expect.element(pathField()).toHaveAccessibleDescription("Checking…");
    // Only the check of this edit enables it.
    await expect.element(add()).not.toHaveAttribute("aria-disabled");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on web and readable");
  });

  it("applies a listing denial to the field when that folder is the selection", async () => {
    const { app, web } = await setup({
      wrap: (client) => ({
        ...client,
        browse: async (host, path) => {
          // Access is revoked after the row check passed, before the listing.
          if (path === "/srv/app") throw new Error("path: permission denied");
          return client.browse(host, path);
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await option("app").click();
    await expect.element(pathField()).toHaveValue("/srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on web and readable");
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.element(option("app")).toHaveAttribute("aria-disabled", "true");
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await expect.element(pathField()).toHaveAccessibleDescription(/permission denied/u);
  });

  it("settles the field when a folder lists after its row check said not connected", async () => {
    let first = true;
    const { app, web } = await setup({
      wrap: (client) => ({
        ...client,
        checkPath: async (target, text) => {
          // The row check of /srv/app says the host is gone, once; the listing works.
          if (text === "/srv/app" && first) {
            first = false;
            return {
              kind: "problem",
              problem: { kind: "unreachable", message: "web is not connected (test)" },
            };
          }
          return client.checkPath(target, text);
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.element(folders("/srv/app")).toBeVisible();
    await expect.element(pathField()).toHaveValue("/srv/app");
    // Not left checking: a fresh check of the selection lands.
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on web and readable");
    await expect.element(add()).not.toHaveAttribute("aria-disabled");
  });

  it("locks the validated folder when its listing is denied after a typed trailing slash", async () => {
    const { app, web } = await setup({
      wrap: (client) => ({
        ...client,
        browse: async (host, path) => {
          if (path === "/srv/app") throw new Error("path: permission denied");
          return client.browse(host, path);
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await pathField().fill("/srv/app/");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on web and readable");
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.element(option("app")).toHaveAttribute("aria-disabled", "true");
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await expect.element(pathField()).toHaveAccessibleDescription(/permission denied/u);
  });

  it("closes an untouched form without asking after Reconnect", async () => {
    const { app, web, projects } = await setup({ down: true });
    const closed: string[] = [];
    await open(app, { kind: "add", host: web }, closed);
    const reconnect = page.getByRole("button", { name: "Reconnect" });
    await expect.element(reconnect).toBeVisible();
    projects.setReachable(web, true);
    await reconnect.click();
    await expect.element(folders("/srv")).toBeVisible();
    // Reconnecting is not input: Escape closes at once.
    await userEvent.keyboard("{Escape}");
    expect(closed).toEqual(["closed"]);
  });

  it("keeps the denial the field check reported before the listing landed", async () => {
    const held = new Map<string, () => void>();
    let asked = 0;
    const { app, web } = await setup({
      wrap: (client) => ({
        ...client,
        checkPath: async (target, text) => {
          if (text !== "/srv/app") return client.checkPath(target, text);
          asked += 1;
          // The first check is the row's and passes; the field's, a moment
          // later, finds the permission gone.
          if (asked === 1) return client.checkPath(target, text);
          return {
            kind: "problem",
            problem: { kind: "unreadable", message: "permission denied (test)" },
          };
        },
        browse: async (host, path) => {
          const view = await client.browse(host, path);
          if (path !== "/srv/app") return view;
          return new Promise<typeof view>((resolve) => held.set(path, () => resolve(view)));
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await pathField().fill("/srv/app");
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => held.size).toBe(1);
    // The field check lands first, with the denial.
    await expect.element(pathField()).toHaveAccessibleDescription(/permission denied/u);
    // The listing lands afterwards and does not lift it.
    held.get("/srv/app")?.();
    await expect.element(folders("/srv/app")).toBeVisible();
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await expect.element(pathField()).toHaveAccessibleDescription(/permission denied/u);
  });

  it("leaves the full-path error when a row for another folder is refused", async () => {
    const { app, web } = await setup({
      wrap: (client) => ({
        ...client,
        checkPath: async (target, text) =>
          text === "/srv/app"
            ? {
                kind: "problem",
                problem: { kind: "unreadable", message: "permission denied (test)" },
              }
            : client.checkPath(target, text),
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await pathField().fill("srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Use a full path such as /srv/app");
    const row = option("app");
    await row.click();
    await expect.element(row).toHaveAttribute("aria-disabled", "true");
    // The row is another folder than the relative text in the field.
    await expect.element(pathField()).toHaveValue("srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Use a full path such as /srv/app");
  });

  it("keeps Add off while the field check is out, after it, and after the delayed listing", async () => {
    const heldListing = new Map<string, () => void>();
    const heldCheck: (() => void)[] = [];
    let asked = 0;
    const { app, web } = await setup({
      wrap: (client) => ({
        ...client,
        checkPath: async (target, text) => {
          if (text !== "/srv/app") return client.checkPath(target, text);
          asked += 1;
          // The first check is the row's, which passes. The second is the
          // field's, sent when its debounce runs out: held, then it finds
          // the folder removed.
          if (asked === 1) return client.checkPath(target, text);
          return new Promise<Awaited<ReturnType<typeof client.checkPath>>>((resolve) => {
            heldCheck.push(() =>
              resolve({
                kind: "problem",
                problem: { kind: "missing", message: "the folder does not exist" },
              }),
            );
          });
        },
        browse: async (host, path) => {
          const view = await client.browse(host, path);
          if (path !== "/srv/app") return view;
          return new Promise<typeof view>((resolve) => heldListing.set(path, () => resolve(view)));
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    // Type the path and press Enter on its row before the debounce runs out.
    await pathField().fill("/srv/app");
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => heldListing.size).toBe(1);
    // The row check passed and the listing is held: the field check is still out.
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await expect.poll(() => heldCheck.length).toBe(1);
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await expect.element(pathField()).toHaveAccessibleDescription("Checking…");
    // It reports the folder was removed: that wins over the row's older success.
    heldCheck[0]?.();
    await expect.element(pathField()).toHaveAccessibleDescription(/does not exist/u);
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    // The delayed listing lands with the saved row success and does not lift it.
    heldListing.get("/srv/app")?.();
    await expect.element(folders("/srv/app")).toBeVisible();
    await expect.element(pathField()).toHaveAccessibleDescription(/does not exist/u);
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
  });

  it("disables This folder for the pointer and the keyboard once its check is refused", async () => {
    const { app, web, projects } = await setup();
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.element(folders("/srv/app")).toBeVisible();
    // Read access is revoked after the folder opened; the field holds another path.
    projects.setFolder({ host: web, path: "/srv/app", problem: "unreadable" });
    await pathField().fill("/srv/other");
    const here = option("This folder");
    await here.click();
    await expect.element(here).toHaveAttribute("aria-disabled", "true");
    await expect.element(here).toHaveAccessibleDescription(/cannot be read/u);
    await expect.element(pathField()).toHaveValue("/srv/other");
    // Neither the pointer, Enter nor Space selects it now.
    await here.click({ force: true });
    here.element().focus();
    await userEvent.keyboard("{Enter}");
    await userEvent.keyboard(" ");
    await expect.element(pathField()).toHaveValue("/srv/other");
  });

  it("keeps Add off for a path typed with a trailing slash while the listing is held", async () => {
    const heldListing = new Map<string, () => void>();
    const heldCheck: (() => void)[] = [];
    const { app, web } = await setup({
      wrap: (client) => ({
        ...client,
        checkPath: async (target, text) => {
          // The row checks /srv/app and passes; the field checks what was typed.
          if (text !== "/srv/app/") return client.checkPath(target, text);
          return new Promise<Awaited<ReturnType<typeof client.checkPath>>>((resolve) => {
            heldCheck.push(() =>
              resolve({
                kind: "problem",
                problem: { kind: "missing", message: "the folder does not exist" },
              }),
            );
          });
        },
        browse: async (host, path) => {
          const view = await client.browse(host, path);
          if (path !== "/srv/app") return view;
          return new Promise<typeof view>((resolve) => heldListing.set(path, () => resolve(view)));
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await pathField().fill("/srv/app/");
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => heldListing.size).toBe(1);
    await expect.poll(() => heldCheck.length).toBe(1);
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    // The field check finds the folder gone, then the delayed listing lands.
    heldCheck[0]?.();
    await expect.element(pathField()).toHaveAccessibleDescription(/does not exist/u);
    heldListing.get("/srv/app")?.();
    await expect.element(folders("/srv/app")).toBeVisible();
    await expect.element(pathField()).toHaveValue("/srv/app/");
    await expect.element(pathField()).toHaveAccessibleDescription(/does not exist/u);
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
  });

  it("keeps Add off for a path typed with a trailing slash when the listing lands first", async () => {
    const { app, web } = await setup({
      wrap: (client) => ({
        ...client,
        checkPath: async (target, text) =>
          text === "/srv/app/"
            ? {
                kind: "problem",
                problem: { kind: "missing", message: "the folder does not exist" },
              }
            : client.checkPath(target, text),
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await pathField().fill("/srv/app/");
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    // The listing lands before the debounce runs out: the field check is still due.
    await expect.element(folders("/srv/app")).toBeVisible();
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await expect.element(pathField()).toHaveAccessibleDescription("Checking…");
    // It then runs and finds the folder gone.
    await expect.element(pathField()).toHaveAccessibleDescription(/does not exist/u);
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
  });

  it("checks the field again when a folder opens after the field was told the host is down", async () => {
    let asked = 0;
    let releaseRow: (() => void) | undefined;
    const { app, web } = await setup({
      wrap: (client) => ({
        ...client,
        checkPath: async (target, text) => {
          if (text !== "/srv/app") return client.checkPath(target, text);
          asked += 1;
          if (asked === 1) {
            // The row's check: held until the field has been told the host is down.
            const view = await client.checkPath(target, text);
            return new Promise<typeof view>((resolve) => {
              releaseRow = () => resolve(view);
            });
          }
          if (asked === 2) {
            return {
              kind: "problem",
              problem: { kind: "unreachable", message: "web is not connected (test)" },
            };
          }
          return client.checkPath(target, text);
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await pathField().fill("/srv/app");
    option("app").element().focus();
    await userEvent.keyboard("{Enter}");
    // The field's own check reports the host is down before the row's success arrives.
    await expect.element(pathField()).toHaveAccessibleDescription(/not connected/u);
    releaseRow?.();
    // The folder lists, so the browser is connected again: the field must say so too.
    await expect.element(folders("/srv/app")).toBeVisible();
    await expect.element(page.getByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on web and readable");
    await expect.element(add()).not.toHaveAttribute("aria-disabled");
  });

  it("offers Reconnect, not only Try again, when the host disconnects after the listing timed out", async () => {
    const { app, web, projects } = await setup();
    projects.setSlow(web, true);
    await open(app, { kind: "add", host: web });
    const retry = page.getByRole("button", { name: "Try again" });
    await expect.element(retry).toBeVisible();
    projects.setSlow(web, false);
    projects.setReachable(web, false);
    await pathField().fill("/srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected \(/u);
    // The confirmed disconnect replaces the timed out listing.
    const reconnect = page.getByRole("button", { name: "Reconnect" });
    await expect.element(reconnect).toBeVisible();
    await expect.element(retry).not.toBeInTheDocument();
    projects.setReachable(web, true);
    await reconnect.click();
    await expect.element(folders("/srv")).toBeVisible();
  });

  it("keeps the disconnect when a relative path is refused in Change path", async () => {
    const { app, web, projects, api } = await setup();
    // The first listing times out, then the host disconnects.
    projects.setSlow(web, true);
    await open(app, { kind: "path", project: api });
    const retry = page.getByRole("button", { name: "Try again" });
    await expect.element(retry).toBeVisible();
    projects.setSlow(web, false);
    projects.setReachable(web, false);
    await pathField().fill("/srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected \(/u);
    const reconnect = page.getByRole("button", { name: "Reconnect" });
    await expect.element(reconnect).toBeVisible();
    // A relative path is refused before the host is asked: it says nothing
    // about the connection, so Reconnect stays.
    await pathField().fill("srv/app");
    // Wait for the check of the relative path to be sent and answered.
    await new Promise((resolve) => setTimeout(resolve, CHECK_DELAY_MS + 200));
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected \(/u);
    await expect.element(reconnect).toBeVisible();
    await expect.element(page.getByRole("button", { name: "Try again" })).not.toBeInTheDocument();
    projects.setReachable(web, true);
    await reconnect.click();
    await expect.element(page.getByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  });

  it("lets a login on another host finish when the first host's login ends meanwhile", async () => {
    const gate = gated();
    let calls = 0;
    const { app, web, db, projects } = await setup({
      second: true,
      down: true,
      wrap: (client) => ({
        ...client,
        // The first login (web's) answers only when released.
        connect: async (host, onPrompt) => {
          calls += 1;
          if (calls === 1) await gate.promise;
          return client.connect(host, onPrompt);
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await page.getByRole("button", { name: "Reconnect" }).click();
    await expect.element(page.getByText("Connecting to web…")).toBeVisible();
    // Switch to db while web's login is pending, and start db's.
    await page.getByRole("button", { name: "Host" }).click();
    await page.getByRole("option", { name: "db" }).click();
    await expect.element(page.getByText(/^Cannot browse folders on db: /u)).toBeVisible();
    projects.setReachable(db, true);
    await page.getByRole("button", { name: "Reconnect" }).click();
    const password = page.getByLabelText("Password", { exact: true });
    await expect.element(password).toBeVisible();
    // web's login ends now. It takes only its own question away.
    projects.setReachable(web, true);
    gate.resolve();
    await new Promise((resolve) => setTimeout(resolve, 100));
    await expect.element(password).toBeVisible();
    await password.fill("secret");
    await userEvent.keyboard("{Enter}");
    // db's login completed: the answer reached it, and Reconnect is gone.
    await expect.element(password).not.toBeInTheDocument();
    await expect.element(page.getByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
    expect(projects.prompts()).toEqual([{ kind: "password", endpoint: `ops@${db}` }]);
  });

  it("lists the folders in the browser mounted by the time the login succeeds", async () => {
    const gate = gated();
    let calls = 0;
    const { app, web } = await setup({
      second: true,
      password: true,
      wrap: (client) => ({
        ...client,
        // The first login (web's) reaches its question only when released.
        connect: async (host, onPrompt) => {
          calls += 1;
          if (calls === 1) await gate.promise;
          return client.connect(host, onPrompt);
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await expect.element(page.getByText(/^Cannot browse folders on web: /u)).toBeVisible();
    await page.getByRole("button", { name: "Reconnect" }).click();
    await expect.element(page.getByText("Connecting to web…")).toBeVisible();
    // Away to db and back to web before web's question arrives: the browser
    // that started the login is gone, and a new one lists web.
    await page.getByRole("button", { name: "Host" }).click();
    await page.getByRole("option", { name: "db" }).click();
    await expect.element(page.getByText(/^Cannot browse folders on db: /u)).toBeVisible();
    await page.getByRole("button", { name: "Host" }).click();
    await page.getByRole("option", { name: "web" }).click();
    await expect.element(page.getByText("Connecting to web…")).toBeVisible();
    gate.resolve();
    const password = page.getByLabelText("Password", { exact: true });
    await expect.element(password).toBeVisible();
    await password.fill("secret");
    await userEvent.keyboard("{Enter}");
    // The login belongs to web, not to the browser that asked: the browser
    // now mounted lists again, with no second Reconnect.
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(page.getByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  });

  it("shows the failure, not the old rows, when the listing after Reconnect is refused", async () => {
    const { app, web, projects } = await setup();
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(option("app")).toBeVisible();
    // A check of another path finds the host disconnected.
    projects.setReachable(web, false);
    await pathField().fill("/srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected \(/u);
    const reconnect = page.getByRole("button", { name: "Reconnect" });
    await expect.element(reconnect).toBeVisible();
    // The access to /srv is revoked before the login.
    projects.setFolder({ host: web, path: "/srv", problem: "unreadable" });
    projects.setReachable(web, true);
    await reconnect.click();
    await expect
      .element(page.getByText(/^Cannot list folders on web: /u))
      .toHaveAttribute("role", "alert");
    await expect.element(page.getByRole("button", { name: "Try again" })).toBeVisible();
    // The rows of the earlier connection are not shown as current.
    await expect.element(option("app")).not.toBeInTheDocument();
    await expect.element(page.getByRole("button", { name: "Reconnect" })).not.toBeInTheDocument();
  });

  it("offers Reconnect while the first listing is still loading when the host disconnects", async () => {
    const { app, web, projects } = await setup({
      wrap: (client) => ({
        ...client,
        // The listing of the saved host never answers.
        browse: (host, path) =>
          host === null ? client.browse(host, path) : new Promise(() => undefined),
      }),
    });
    projects.setReachable(web, false);
    await open(app, { kind: "add", host: web });
    await pathField().fill("/srv/app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription(/^Cannot check the folder: web is not connected \(/u);
    await expect.element(page.getByRole("button", { name: "Reconnect" })).toBeVisible();
    await expect.element(page.getByRole("button", { name: "Try again" })).not.toBeInTheDocument();
  });

  it("keeps a folder with a mode-bit hint usable: it is clicked and opened with Enter", async () => {
    const { app, web } = await setup({
      folders: (host) => [{ host, path: "/srv/acl", modeHint: true }],
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    const row = option("acl");
    // The bits hint at no access, an ACL grants it: the row is not locked.
    await expect.element(row).toHaveAttribute("data-hint", "true");
    await expect.element(row).not.toHaveAttribute("aria-disabled");
    await expect.element(row).toHaveAccessibleDescription(/mode bits hint/u);
    await row.click();
    await expect.element(pathField()).toHaveValue("/srv/acl");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on web and readable");
    row.element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.element(folders("/srv/acl")).toBeVisible();
  });

  it("locks a folder with a mode-bit hint only once a live check refuses it", async () => {
    const { app, web, projects } = await setup({
      folders: (host) => [{ host, path: "/srv/acl", modeHint: true }],
    });
    await open(app, { kind: "add", host: web });
    await expect.element(folders("/srv")).toBeVisible();
    await pathField().fill("/srv/other");
    // The live check now refuses it.
    projects.setFolder({ host: web, path: "/srv/acl", problem: "unreadable", modeHint: true });
    const row = option("acl");
    await expect.element(row).not.toHaveAttribute("aria-disabled");
    await row.click();
    await expect.element(row).toHaveAttribute("aria-disabled", "true");
    await expect.element(pathField()).toHaveValue("/srv/other");
    // Neither a click nor Enter selects it now.
    await row.click({ force: true });
    row.element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.element(pathField()).toHaveValue("/srv/other");
  });

  it("marks a folder the host refused to open as denied, with the host's reason", async () => {
    const { app, web } = await setup({
      folders: (host) => [{ host, path: "/srv/code/app" }],
      wrap: (client) => ({
        ...client,
        browse: async (host, path) => {
          if (path === "/srv/code") throw new Error("path: permission denied");
          return client.browse(host, path);
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    // From the keyboard: a click would select the folder before it opens.
    option("code").element().focus();
    await userEvent.keyboard("{Enter}");
    await expect
      .element(page.getByRole("alert"))
      .toHaveTextContent("Cannot open /srv/code: permission denied");
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(option("code")).toHaveAttribute("aria-disabled", "true");
    // The folder that was refused is not left in the field.
    await expect.element(pathField()).toHaveValue("");
  });

  it("shows the first 5 000 folders of a huge folder and counts the rest", async () => {
    const { app, web } = await setup({
      folders: (host) =>
        Array.from({ length: 5003 }, (_, i) => ({
          host,
          path: `/srv/big/d${String(i).padStart(4, "0")}`,
        })),
    });
    await open(app, { kind: "add", host: web });
    await option("big").dblClick();
    await expect.element(folders("/srv/big")).toBeVisible();
    await expect
      .element(page.getByText("3 more folders are not shown. Type the path to use one."))
      .toBeVisible();
    expect(folders("/srv/big").element().querySelectorAll('[role="option"]')).toHaveLength(5001);
  });

  it("lands only the last listing asked for", async () => {
    const held = new Map<string, () => void>();
    const { app, web } = await setup({
      folders: (host) => [{ host, path: "/srv/code/app" }],
      wrap: (client) => ({
        ...client,
        browse: async (host, path) => {
          const view = await client.browse(host, path);
          if (path === null) return view;
          return new Promise<typeof view>((resolve) => held.set(path, () => resolve(view)));
        },
      }),
    });
    await open(app, { kind: "add", host: web });
    await option("code").dblClick();
    await page.getByRole("button", { name: "Up one folder" }).click();
    await expect.poll(() => held.size).toBe(2);
    held.get("/")?.();
    await expect.element(folders("/")).toBeVisible();
    held.get("/srv/code")?.();
    await new Promise((resolve) => setTimeout(resolve, 50));
    await expect.element(folders("/")).toBeVisible();
    await expect.element(pathField()).toHaveValue("/");
  });

  it("picks the host with the shared Select and disables Telnet hosts with a reason", async () => {
    const { app, projects, web } = await setup();
    await open(app, { kind: "add", host: null });
    const picker = page.getByRole("button", { name: "Host" });
    await expect.element(picker).toHaveAttribute("aria-haspopup", "listbox");
    await expect.element(picker).toHaveTextContent("This computer");
    await picker.click();
    const telnet = page.getByRole("option", { name: /^switch/u });
    await expect.element(telnet).toHaveAttribute("aria-disabled", "true");
    expect(telnet.element().textContent).toBe(`switch${TELNET_NO_FOLDERS}`);
    await page.getByRole("option", { name: "web" }).click();
    await expect.element(folders("/srv")).toBeVisible();
    // This computer lists nothing in the dialog: only web was asked.
    expect(projects.browsed()).toEqual([`${web}:/srv`]);
  });

  it("does not list or check folders of a Telnet host", async () => {
    const { app, projects, telnet } = await setup();
    const before = projects.commandsRun();
    await open(app, { kind: "add", host: telnet });
    await expect.element(pathField()).toHaveAccessibleDescription(TELNET_NO_FOLDERS);
    await pathField().fill("/srv/app");
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await new Promise((resolve) => setTimeout(resolve, 400));
    expect(projects.browsed()).toEqual([]);
    expect(projects.commandsRun()).toBe(before);
  });

  it("asks before Escape drops a typed path, and closes at once when nothing was typed", async () => {
    const { app } = await setup();
    const closed: string[] = [];
    const screen = await open(app, { kind: "add", host: null }, closed);
    await expect.element(pathField()).toHaveFocus();
    await userEvent.keyboard("{Escape}");
    expect(closed).toEqual(["closed"]);
    await screen.unmount();
    await open(app, { kind: "add", host: null }, closed);
    await pathField().fill("/home/me/code");
    await userEvent.keyboard("{Escape}");
    await expect
      .element(page.getByRole("heading", { name: "Discard unsaved input?" }))
      .toBeVisible();
    expect(closed).toEqual(["closed"]);
    await page.getByRole("button", { name: "Keep editing" }).click();
    await expect.element(pathField()).toHaveValue("/home/me/code");
  });

  it("keeps the Add button off while the folder is being checked", async () => {
    const { app } = await setup();
    await open(app, { kind: "add", host: null });
    await pathField().fill("/home/me/code");
    await expect.element(pathField()).toHaveAccessibleDescription("Checking…");
    await expect.element(add()).toHaveAttribute("aria-disabled", "true");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on This computer and readable");
    await expect.element(add()).not.toHaveAttribute("aria-disabled");
  });

  it("offers the system's folder dialog on This computer instead of listing its folders", async () => {
    const { app, projects } = await setup();
    await open(app, { kind: "add", host: null });
    await expect.element(page.getByRole("button", { name: "Browse…" })).toBeVisible();
    await expect
      .element(page.getByRole("listbox", { name: /^Folders in /u }))
      .not.toBeInTheDocument();
    expect(projects.browsed()).toEqual([]);
  });

  it("shows a normal drive path after Browse returns an extended Windows path", async () => {
    const path = "C:\\Users\\demo\\.docker";
    const { app, projects } = await setup({
      localWindows: true,
      folders: () => [{ host: null, path }],
    });
    await open(app, { kind: "add", host: null });
    projects.setLocalChoice("\\\\?\\C:\\Users\\demo\\.docker");
    await page.getByRole("button", { name: /^Browse/u }).click();
    await expect.element(pathField()).toHaveValue(path);
    await expect.element(add()).not.toHaveAttribute("aria-disabled");
    await add().click();
    await expect
      .poll(() =>
        app.projects.getSnapshot().projects.some((p) => p.host === null && p.path === path),
      )
      .toBe(true);
  });

  it("fills the field and the name from the folder the system dialog returns", async () => {
    const { app, projects } = await setup();
    await open(app, { kind: "add", host: null });
    await expect.element(pathField()).toHaveValue("");
    projects.setLocalChoice("/home/me/code/app");
    await page.getByRole("button", { name: "Browse…" }).click();
    await expect.element(pathField()).toHaveValue("/home/me/code/app");
    await expect.element(nameField()).toHaveValue("app");
    await expect
      .element(pathField())
      .toHaveAccessibleDescription("Folder found on This computer and readable");
    await expect.element(add()).not.toHaveAttribute("aria-disabled");
    // An empty field opens the dialog where the system chooses.
    expect(projects.localChoices()).toEqual([null]);
  });

  it("leaves the field as it was when the system dialog is closed", async () => {
    const { app, projects } = await setup();
    await open(app, { kind: "add", host: null });
    await pathField().fill("/home/me/code");
    projects.setLocalChoice(null);
    const browse = page.getByRole("button", { name: "Browse…" });
    await browse.click();
    // The dialog opened at the typed folder.
    await expect.poll(() => projects.localChoices()).toEqual(["/home/me/code"]);
    await expect.element(browse).toBeEnabled();
    await expect.element(pathField()).toHaveValue("/home/me/code");
    await expect.element(nameField()).toHaveValue("code");
  });

  it("says why a chosen folder cannot be used and keeps the field", async () => {
    const { app, projects } = await setup();
    await open(app, { kind: "add", host: null });
    await pathField().fill("/home/me/code");
    const why =
      "the chosen folder's name is not valid text, so it cannot be used as a project folder";
    const refused = Promise.reject(new Error(why));
    // Held until the click awaits it, so it is not reported as unhandled first.
    refused.catch(() => undefined);
    projects.setLocalChoice(refused);
    await page.getByRole("button", { name: "Browse…" }).click();
    await expect.element(page.getByRole("dialog").getByText(why)).toBeVisible();
    await expect.element(pathField()).toHaveValue("/home/me/code");
  });

  it("drops the system dialog's folder when the field was typed in meanwhile", async () => {
    const { app, projects } = await setup();
    await open(app, { kind: "add", host: null });
    const late = later();
    projects.setLocalChoice(late.promise);
    await page.getByRole("button", { name: "Browse…" }).click();
    await expect.poll(() => projects.localChoices()).toEqual([null]);
    await pathField().fill("/home/me/code");
    late.resolve("/home/me/other");
    await expect.element(page.getByRole("button", { name: "Browse…" })).toBeEnabled();
    await expect.element(pathField()).toHaveValue("/home/me/code");
  });

  it("changes a project's path and leaves its open tabs running", async () => {
    const closes = { count: 0 };
    const { app, api } = await setup({ closes });
    expect(app.tabs.newTerminalIn(api).ok).toBe(true);
    const tabs = app.workspace.getSnapshot().tabs.map((t) => t.id);
    const closed: string[] = [];
    await open(app, { kind: "path", project: api }, closed);
    await expect
      .element(page.getByRole("dialog", { name: "Change path of api" }))
      .toHaveAccessibleDescription("Open tabs keep running in their current folder.");
    await expect.element(folders("/srv")).toBeVisible();
    await expect.element(pathField()).toHaveValue("/srv/api");
    const save = page.getByRole("button", { name: "Save" });
    await expect.element(save).toHaveAccessibleDescription("Choose another folder");
    await option("app").click();
    await expect.element(save).not.toHaveAttribute("aria-disabled");
    await save.click();
    expect(closed).toEqual(["closed"]);
    const moved = app.projects.getSnapshot().projects.find((p) => p.id === api.id);
    expect(moved?.path).toBe("/srv/app");
    expect(app.workspace.getSnapshot().tabs.map((t) => t.id)).toEqual(tabs);
    expect(closes.count).toBe(0);
  });

  it("changes the path of a project with a shell open, which stays in its folder", async () => {
    const started: (string | null)[] = [];
    const closes = { count: 0 };
    const { app, projects } = await setup({ started, closes });
    const { added: local } = await app.projects.add({
      host: null,
      path: "/home/me/code/app",
      name: "app",
    });
    const project = app.projects.getSnapshot().projects.find((p) => p.id === local.id);
    if (!project) throw new Error("no project");
    expect(app.tabs.newTerminalIn(project).ok).toBe(true);
    const tab = app.workspace.getSnapshot().tabs.find((t) => t.project === local.id);
    if (!tab) throw new Error("no tab");
    const terminal = app.workspace.terminal(paneIds(tab.root)[0] ?? "");
    if (!terminal) throw new Error("no terminal");
    const host = document.createElement("div");
    document.body.append(host);
    terminal.attach(host);
    await expect.poll(() => terminal.getStatus().kind).toBe("running");
    expect(started).toEqual(["/home/me/code/app"]);
    await open(app, { kind: "path", project });
    projects.setLocalChoice("/home/me/code/web");
    await page.getByRole("button", { name: "Browse…" }).click();
    await expect.element(pathField()).toHaveValue("/home/me/code/web");
    const save = page.getByRole("button", { name: "Save" });
    await expect.element(save).not.toHaveAttribute("aria-disabled");
    await save.click();
    expect(app.projects.getSnapshot().projects.find((p) => p.id === local.id)?.path).toBe(
      "/home/me/code/web",
    );
    // The shell was not started again in the new folder: it runs where it began.
    await new Promise((resolve) => setTimeout(resolve, 50));
    expect(started).toEqual(["/home/me/code/app"]);
    expect(closes.count).toBe(0);
    expect(terminal.getStatus().kind).toBe("running");
    expect(app.workspace.getSnapshot().tabs.find((t) => t.project === local.id)?.id).toBe(tab.id);
    host.remove();
  });

  it("renames a project", async () => {
    const { app, api } = await setup();
    const closed: string[] = [];
    await open(app, { kind: "rename", project: api }, closed);
    const save = page.getByRole("button", { name: "Save" });
    await expect.element(save).toHaveAccessibleDescription("The name is unchanged");
    await nameField().fill("billing");
    await save.click();
    expect(closed).toEqual(["closed"]);
    expect(app.projects.getSnapshot().projects.find((p) => p.id === api.id)?.name).toBe("billing");
  });
});

describe("Add project from the host tree", () => {
  it("selects the new project with no tabs and opens its host", async () => {
    const { app, web } = await setup();
    app.tree.setOpen(hostKey(web), false);
    await render(
      <div style={{ width: 280, height: 700, display: "flex", flexDirection: "column" }}>
        <HostsPanel shell={app} onConnect={() => {}} />
      </div>,
    );
    const opener = page.getByRole("button", { name: "More actions for web" });
    await opener.click();
    await page.getByRole("menuitem", { name: "Add project…" }).click();
    const dialog = page.getByRole("dialog", { name: "Add project" });
    await expect.element(dialog.getByRole("button", { name: "Host" })).toHaveTextContent("web");
    await option("app").click();
    await expect.element(add()).not.toHaveAttribute("aria-disabled");
    await add().click();
    await expect.element(dialog).not.toBeInTheDocument();
    const added = app.projects.getSnapshot().projects.find((p) => p.path === "/srv/app");
    expect(added?.name).toBe("app");
    expect(app.getState().pickedProject).toBe(added?.id);
    expect(app.tree.getSnapshot().isOpen(hostKey(web))).toBe(true);
    const row = page.getByRole("treeitem", { name: "app", exact: true });
    await expect.element(row).toHaveAttribute("aria-selected", "true");
    expect(
      app.workspace.getSnapshot().tabs.filter((t) => app.tabs.tabPlace(t).project === added?.id),
    ).toEqual([]);
    // The menu that opened the dialog is gone: the tree takes focus back.
    await expect
      .poll(() =>
        page
          .getByRole("complementary", { name: "Hosts" })
          .element()
          .contains(document.activeElement),
      )
      .toBe(true);
  });

  it("returns focus to the + button when the dialog closes", async () => {
    const { app } = await setup();
    await render(
      <div style={{ width: 280, height: 700, display: "flex", flexDirection: "column" }}>
        <HostsPanel shell={app} onConnect={() => {}} />
      </div>,
    );
    const plus = page.getByRole("button", { name: "Add project on web" });
    await plus.click();
    await expect.element(pathField()).toHaveFocus();
    await userEvent.keyboard("{Tab}{Tab}{Tab}{Tab}{Tab}{Tab}{Tab}{Tab}{Tab}{Tab}");
    expect(page.getByRole("dialog").element().contains(document.activeElement)).toBe(true);
    await page.getByRole("button", { name: "Cancel" }).click();
    await expect.element(plus).toHaveFocus();
  });
});
