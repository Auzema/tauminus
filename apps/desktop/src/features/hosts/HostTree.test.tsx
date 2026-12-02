// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { describe, expect, it } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import type { ProjectView } from "@/ipc/index.ts";

import type { HostNode, TabRef } from "./host-tree.ts";
import { HostTree, type HostTreeProps, NO_ADD_PROJECT, VIRTUAL_AT } from "./HostTree.tsx";
import { TreeState, hostKey, projectKey } from "./tree-state.ts";

const LOCAL: HostNode = { id: null, label: "This computer", guarded: false, saved: undefined };
const WEB: HostNode = { id: "web", label: "web", guarded: true, saved: undefined };
const DB: HostNode = { id: "db", label: "db", guarded: false, saved: undefined };

function project(id: string, host: string | null, extra: Partial<ProjectView> = {}): ProjectView {
  return {
    id,
    host,
    hostKnown: true,
    path: `/srv/${id}`,
    name: id,
    origin: { kind: "manual" },
    order: 0,
    home: false,
    ...extra,
  };
}

const PROJECTS = [
  project("home", null, { name: "Home", home: true }),
  project("api", "web", { origin: { kind: "herdr", space: "s1" } }),
  project("ui", "web"),
];
const TABS: TabRef[] = [
  { id: "t1", host: null, project: "home" },
  { id: "t2", host: "web", project: "api" },
];

interface Calls {
  selected: string[];
  activated: string[];
  newTerminal: string[];
}

async function show(overrides: Partial<HostTreeProps> = {}) {
  const tree = overrides.tree ?? new TreeState();
  const calls: Calls = { selected: [], activated: [], newTerminal: [] };
  const screen = await render(
    <div style={{ width: 280, height: 600, display: "flex", flexDirection: "column" }}>
      <HostTree
        hosts={[LOCAL, WEB, DB]}
        projects={PROJECTS}
        tabs={TABS}
        tree={tree}
        tmuxTabs={new Set(["t2"])}
        activeTab="t1"
        selectedProject="home"
        localOs="Linux"
        titleOf={(id) => ({ subscribe: () => () => {}, title: `title ${id}`, defaultTitle: "" })}
        onSelectProject={(p) => calls.selected.push(p.id)}
        onActivateTab={(id) => calls.activated.push(id)}
        onNewTerminal={(p) => calls.newTerminal.push(p.id)}
        hostMenu={(host) => [{ label: `Connect ${host.label}`, run: () => {} }]}
        {...overrides}
      />
    </div>,
  );
  return { screen, tree, calls };
}

/** The color a token resolves to here. */
function probe(token: string): string {
  const el = document.createElement("span");
  el.style.color = `var(${token})`;
  document.body.append(el);
  const color = getComputedStyle(el).color;
  el.remove();
  return color;
}

const item = (name: string | RegExp) => page.getByRole("treeitem", { name, exact: true });
const names = () =>
  page
    .getByRole("treeitem")
    .elements()
    .map((el) => el.getAttribute("aria-label"));

describe("HostTree", () => {
  it("lists This computer first, projects under hosts, and starts with tab lists closed", async () => {
    await show();
    await expect.element(page.getByRole("tree", { name: "Hosts and projects" })).toBeVisible();
    expect(names()).toEqual(["This computer", "Home", "web", "api", "ui", "db", "Add project"]);
    await expect.element(item("This computer")).toHaveAttribute("aria-level", "1");
    await expect.element(item("api")).toHaveAttribute("aria-level", "2");
    await expect.element(item("api")).toHaveAttribute("aria-expanded", "false");
    await expect.element(item("web")).toHaveAttribute("aria-expanded", "true");
    // Projects and tabs hang from guides.
    expect(item("api").element().querySelectorAll("[data-guide]")).toHaveLength(1);
    expect(item("Home").element().querySelectorAll("[data-guide]")).toHaveLength(1);
    expect(item("web").element().querySelectorAll("[data-guide]")).toHaveLength(0);
  });

  it("shows or hides a host's projects on a click on the host, and closes no tab", async () => {
    const { tree } = await show();
    await item("web").click();
    expect(names()).toEqual(["This computer", "Home", "web", "db", "Add project"]);
    expect(tree.isOpen(hostKey("web"))).toBe(false);
    await page.getByText("web", { exact: true }).click();
    expect(names()).toContain("api");
  });

  it("selects a project on a click and opens its tabs only from the chevron", async () => {
    const { calls } = await show();
    await item("api").click();
    expect(calls.selected).toEqual(["api"]);
    expect(names()).not.toContain("title t2");
    await page.getByRole("button", { name: "Show tabs in api" }).click();
    expect(calls.selected).toEqual(["api"]);
    expect(names()).toContain("title t2");
    await expect.element(item("api")).toHaveAttribute("aria-expanded", "true");
    await item("title t2").click();
    expect(calls.activated).toEqual(["t2"]);
    await page.getByRole("button", { name: "Hide tabs in api" }).click();
    expect(names()).not.toContain("title t2");
  });

  it("marks the selected project and the active tab", async () => {
    const tree = new TreeState();
    tree.setOpen(projectKey("home"), true);
    await show({ tree });
    await expect.element(item("Home")).toHaveAttribute("aria-selected", "true");
    await expect.element(item("api")).toHaveAttribute("aria-selected", "false");
    await expect.element(item("title t1")).toHaveAttribute("aria-selected", "true");
  });

  it("offers Add project on a host without projects and New terminal in an empty project", async () => {
    const tree = new TreeState();
    tree.setOpen(projectKey("ui"), true);
    const { calls } = await show({ tree });
    const add = item("Add project");
    await expect.element(add).toHaveAttribute("aria-disabled", "true");
    await expect.element(add).toHaveAccessibleDescription(NO_ADD_PROJECT);
    const fresh = item("New terminal");
    await fresh.click();
    expect(calls.newTerminal).toEqual(["ui"]);
  });

  it("shows Herdr and tmux marks only while the tab list is closed", async () => {
    await show();
    await expect
      .element(item("api"))
      .toHaveAccessibleDescription("From Herdr on web Has tmux tabs");
    await expect.element(item("ui")).not.toHaveAccessibleDescription(/tmux/u);
    await page.getByRole("button", { name: "Show tabs in api" }).click();
    expect(item("api").element().querySelector("[data-marker]")).toBeNull();
  });

  it("gives hosts the secondary text and projects the brighter one", async () => {
    await show();
    const root = getComputedStyle(document.documentElement);
    expect(root.getPropertyValue("--tm-text")).not.toBe(root.getPropertyValue("--tm-text2"));
    const hostName = page.getByText("web", { exact: true }).element();
    const projectName = page.getByText("api", { exact: true }).element();
    expect(getComputedStyle(hostName).color).toBe(probe("--tm-text2"));
    expect(getComputedStyle(projectName).color).toBe(probe("--tm-text"));
  });

  it("shows a prod tag, a neutral status and the row buttons on hover or focus", async () => {
    await show();
    const web = item("web");
    await expect.element(web.getByText("prod", { exact: true })).toBeVisible();
    expect(web.element().querySelector("[data-status]")?.getAttribute("data-status")).toBe(
      "unknown",
    );
    await expect.element(item("db").getByText("prod")).not.toBeInTheDocument();
    const actions = () => {
      const box = web.element().querySelector("[data-row-actions]");
      return box ? getComputedStyle(box).opacity : "missing";
    };
    expect(actions()).toBe("0");
    await web.hover();
    expect(actions()).toBe("1");
    await page.getByText("db", { exact: true }).hover();
    expect(actions()).toBe("0");
    const addProject = page.getByRole("button", { name: "Add project on web" });
    await expect.element(addProject).toHaveAttribute("aria-disabled", "true");
    await expect.element(addProject).toHaveAccessibleDescription(NO_ADD_PROJECT);
    await page.getByRole("button", { name: "More actions for web" }).click();
    await expect.element(page.getByRole("menuitem", { name: "Connect web" })).toBeVisible();
    // The host stays open: the button is not a click on the row.
    await expect.element(web).toHaveAttribute("aria-expanded", "true");
  });

  it("moves with the arrow keys, Home and End, and opens and closes with Right and Left", async () => {
    const { tree, calls } = await show();
    await item("This computer").click();
    // The click closed This computer; open it again from the keyboard.
    await expect.element(item("This computer")).toHaveFocus();
    await userEvent.keyboard("{ArrowRight}");
    expect(tree.isOpen(hostKey(null))).toBe(true);
    await userEvent.keyboard("{ArrowRight}");
    await expect.element(item("Home")).toHaveFocus();
    await userEvent.keyboard("{ArrowDown}");
    await expect.element(item("web")).toHaveFocus();
    await userEvent.keyboard("{ArrowDown}{ArrowRight}");
    expect(tree.isOpen(projectKey("api"))).toBe(true);
    await userEvent.keyboard("{ArrowRight}");
    await expect.element(item("title t2")).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    expect(calls.activated).toEqual(["t2"]);
    await userEvent.keyboard("{ArrowLeft}");
    await expect.element(item("api")).toHaveFocus();
    await userEvent.keyboard("{ArrowLeft}");
    expect(tree.isOpen(projectKey("api"))).toBe(false);
    await userEvent.keyboard("{End}");
    await expect.element(item("Add project")).toHaveFocus();
    await userEvent.keyboard("{Home}");
    await expect.element(item("This computer")).toHaveFocus();
    await userEvent.keyboard(" ");
    expect(tree.isOpen(hostKey(null))).toBe(false);
    // One row holds the tab stop.
    expect(
      page
        .getByRole("treeitem")
        .elements()
        .filter((el) => el.tabIndex === 0),
    ).toHaveLength(1);
  });

  it("keeps only the rows in view in the DOM above 500 rows, and still reaches the last", async () => {
    const hosts = Array.from({ length: 2000 }, (_, i) => ({
      ...DB,
      id: `h${i}`,
      label: `host ${String(i).padStart(4, "0")}`,
    }));
    await show({ hosts, projects: [], tabs: [] });
    const tree = page.getByRole("tree");
    await expect.element(tree).toHaveAttribute("data-virtual", "true");
    const rendered = page.getByRole("treeitem").elements().length;
    expect(rendered).toBeGreaterThan(0);
    expect(rendered).toBeLessThan(100);
    await item("host 0000").click();
    await userEvent.keyboard("{End}");
    await expect.element(item("Add project").last()).toHaveFocus();
    await expect.element(item("host 1999")).toBeInTheDocument();
    expect(page.getByRole("treeitem").elements().length).toBeLessThan(100);
  });

  it("renders every row at or under 500", async () => {
    const hosts = Array.from({ length: VIRTUAL_AT / 2 }, (_, i) => ({ ...DB, id: `h${i}` }));
    await show({ hosts, projects: [], tabs: [] });
    await expect.element(page.getByRole("tree")).not.toHaveAttribute("data-virtual");
    expect(page.getByRole("treeitem").elements()).toHaveLength(VIRTUAL_AT);
  });

  it("brings a revealed tab into view", async () => {
    const hosts = Array.from({ length: 1000 }, (_, i) => ({ ...DB, id: `h${i}`, label: `h${i}` }));
    const tree = new TreeState();
    tree.collapseAll();
    await show({
      tree,
      hosts: [...hosts, WEB],
      tabs: [...TABS, { id: "t9", host: "web", project: "ui" }],
    });
    expect(names()).not.toContain("title t9");
    tree.reveal("web", "ui", "t9");
    await expect.element(item("title t9")).toBeInViewport();
    expect(tree.isOpen(projectKey("api"))).toBe(false);
  });
});
