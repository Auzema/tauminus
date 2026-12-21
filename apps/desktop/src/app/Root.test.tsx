// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { StrictMode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { setTheme, resetTheme } from "@/design/test-support.tsx";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSnippets } from "@/ipc/fake-snippets.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeLayout } from "@/ipc/fake-layout.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import type { SessionClient, TerminalSession } from "@/ipc/index.ts";
import type { LayoutClient } from "@/ipc/layout.ts";

import { Root } from "./Root.tsx";
import { loadKeymap } from "@/features/keymap/editing.ts";
import { Workbench } from "@/app/workbench.ts";

const bar = () => page.getByRole("contentinfo", { name: "Status bar" });

/** The Name field of the open Add host dialog. */
const name = () => {
  const label = [...document.querySelectorAll('[role="dialog"] label')].find(
    (l) => l.textContent === "Name",
  );
  const control = label instanceof HTMLLabelElement ? label.control : null;
  return control instanceof HTMLInputElement ? control : null;
};
const modal = () => document.querySelector('[role="dialog"][aria-modal="true"]');
const dock = () => document.querySelector('aside[aria-label="Hosts"]');
const rail = () => document.querySelector('nav[aria-label="Hosts (collapsed)"]');
const openFlyout = () => document.querySelector("dialog.tm-flyout");
const query = () =>
  document.querySelector<HTMLInputElement>('input[aria-label="Search hosts"]')?.value;

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
  resetTheme();
});

function shell(
  sessions: SessionClient = fakeSessions,
  hosts = fakeHosts(),
  layout?: LayoutClient,
): Workbench {
  const made = new Workbench({
    sessions,
    hosts,
    ...(layout ? { layout } : {}),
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

describe("Root", () => {
  it("sends a remapped edge key through xterm once and keeps modal input out", async () => {
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    const { keymap, problems } = loadKeymap(
      JSON.stringify({ other: { "pane.focusLeft": ["f7"] } }),
      "other",
    );
    expect(problems).toEqual([]);
    app.setState({ ...app.getState(), keymap });
    await render(<Root shell={app} />);
    const pane = app.activeController()!;
    await vi.waitFor(() => expect(pane.status.kind).toBe("running"));
    const writes: string[] = [];
    const listener = pane.terminal.onData((data) => writes.push(data));
    try {
      pane.focus();
      await userEvent.keyboard("{F7}");
      expect(writes).toEqual(["\x1b[18~"]);
      app.setPaletteOpen(true);
      await expect.element(page.getByRole("combobox", { name: "Search commands" })).toHaveFocus();
      await userEvent.keyboard("test{F7}");
      expect(writes).toEqual(["\x1b[18~"]);
    } finally {
      listener.dispose();
    }
  });

  it("reopens phone navigation in the saved language and preserves user-supplied titles", async () => {
    const tabTitle = "Settings";
    const storage = sessionStorage;
    const client = fakeSettings(storage);
    await client.set("appearance.language", "vi");
    try {
      await page.viewport(390, 844);
      const app = new Workbench({
        sessions: fakeSessions,
        hosts: fakeHosts(),
        settings: fakeSettings(storage),
        vault: fakeVault(),
        userAgent: "test",
        storage,
        root: document.documentElement,
        clipboard: undefined,
      });
      shells.push(app);
      app.workspace.newTab(HOME_TERMINAL);
      app.workspace.renameTab(app.workspace.activeTab!.id, tabTitle);
      await app.settings.load();
      const view = await render(<Root shell={app} />);
      const nav = view.getByRole("navigation", { name: "Các màn hình làm việc" });
      await expect.element(nav.getByRole("button", { name: "Dòng lệnh" })).toBeVisible();
      await expect
        .element(view.getByRole("banner").getByRole("heading", { name: tabTitle, exact: true }))
        .toBeVisible();
      await nav.getByRole("button", { name: "Thêm" }).click();
      await view.getByRole("button", { name: "Cài đặt", exact: true }).click();
      await expect.element(view.getByRole("dialog", { name: "Cài đặt" })).toBeVisible();
    } finally {
      await client.resetGroup("appearance");
      document.documentElement.lang = "en";
      await page.viewport(1200, 760);
    }
  });

  it("updates the phone header when a different already-named tab gains focus", async () => {
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    const one = app.workspace.activeTab!.id;
    app.workspace.renameTab(one, "First terminal");
    app.workspace.newTab(HOME_TERMINAL);
    const two = app.workspace.activeTab!.id;
    app.workspace.renameTab(two, "Second terminal");
    const labels = app.tabNames.getSnapshot();
    try {
      await page.viewport(390, 844);
      const view = await render(<Root shell={app} />);
      await expect
        .element(
          view.getByRole("banner").getByRole("heading", { name: "Second terminal", exact: true }),
        )
        .toBeVisible();
      app.tabs.showTab(one);
      await expect
        .element(
          view.getByRole("banner").getByRole("heading", { name: "First terminal", exact: true }),
        )
        .toBeVisible();
      expect(app.tabNames.getSnapshot()).toBe(labels);
    } finally {
      await page.viewport(1200, 760);
    }
  });

  it("opens no session twice and closes none when StrictMode mounts it again", async () => {
    setTheme("light");
    const opened: TerminalSession[] = [];
    const closes: ReturnType<typeof vi.spyOn>[] = [];
    const sessions: SessionClient = {
      async open(spec, size, events) {
        const session = await fakeSessions.open(spec, size, events);
        opened.push(session);
        closes.push(vi.spyOn(session, "close"));
        return session;
      },
    };
    const app = shell(sessions);
    app.workspace.newTab(HOME_TERMINAL);
    const view = await render(
      <StrictMode>
        <Root shell={app} />
      </StrictMode>,
    );
    const terminal = app.workspace.terminal(app.workspace.activeTab!.focused)!;
    await vi.waitFor(() => expect(terminal.getStatus().kind).toBe("running"));
    expect(opened).toHaveLength(1);

    // A remount of the whole root: the terminal and its session stay.
    await view.rerender(
      <StrictMode>
        <Root key="again" shell={app} />
      </StrictMode>,
    );
    await view.unmount();
    await render(
      <StrictMode>
        <Root shell={app} />
      </StrictMode>,
    );
    expect(app.workspace.terminal(app.workspace.activeTab!.focused)).toBe(terminal);
    expect(terminal.getStatus().kind).toBe("running");
    expect(opened).toHaveLength(1);
    for (const close of closes) expect(close).not.toHaveBeenCalled();
  });

  it("shows the frame with one local shell and the status Local shell", async () => {
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    const view = await render(<Root shell={app} />);
    await expect.element(view.getByRole("banner")).toBeVisible();
    await expect
      .element(view.getByRole("banner").getByRole("button", { name: "Search commands" }))
      .toBeVisible();
    await expect.element(view.getByRole("tablist", { name: "Terminal tabs" })).toBeVisible();
    await expect.element(bar().getByText("Local shell", { exact: true })).toBeVisible();
  });

  it("draws its own title bar: the header moves the window, its window buttons do not", async () => {
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    const view = await render(<Root shell={app} />);
    const header = view.getByRole("banner");
    await expect.element(header).toHaveAttribute("data-tauri-drag-region");
    const controls = header.getByRole("group", { name: "Window" });
    await expect.element(controls).toBeVisible();
    const buttons = [...controls.element().querySelectorAll("button")];
    expect(buttons.map((b) => b.getAttribute("aria-label"))).toEqual([
      "Minimize",
      "Maximize",
      "Close to tray",
    ]);
    for (const button of buttons) {
      expect(button.closest("[data-tauri-drag-region]")).toBe(header.element());
    }
    // Only the header and its spacer are drag regions; nothing else in the window is.
    const regions = [...document.querySelectorAll("[data-tauri-drag-region]")];
    expect(regions).toHaveLength(2);
    expect(regions.every((r) => header.element().contains(r))).toBe(true);
  });

  it("opens a phone browser directly into the app header", async ({ onTestFinished }) => {
    const { innerWidth, innerHeight } = window;
    onTestFinished(() => page.viewport(innerWidth, innerHeight));
    await page.viewport(390, 844);
    const view = await render(<Root shell={shell()} />);
    expect(view.getByRole("group", { name: "Window" }).query()).toBeNull();
    expect(view.getByRole("banner").element().getBoundingClientRect().top).toBe(0);
  });

  it("keeps the desktop workspace on launch and resize without the phone flag", async ({
    onTestFinished,
  }) => {
    const { innerWidth, innerHeight } = window;
    vi.stubEnv("VITE_TAUMINUS_PHONE_LAYOUT", undefined);
    vi.stubGlobal("isTauri", true);
    onTestFinished(async () => {
      vi.unstubAllGlobals();
      vi.unstubAllEnvs();
      await page.viewport(innerWidth, innerHeight);
    });
    await page.viewport(683, 760);
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    const view = await render(<Root shell={app} />);
    const tabs = view.getByRole("tablist", { name: "Terminal tabs" });
    await expect.element(tabs).toBeVisible();
    const original = tabs.element();
    const resize = async (width: number, mode: "wide" | "medium" | "narrow") => {
      await page.viewport(width, 760);
      await vi.waitFor(() => expect(app.getState().frameMode).toBe(mode));
      expect(tabs.element()).toBe(original);
      expect(app.windowLayout.isPhone).toBe(false);
      expect(document.querySelector(".tm-phone-frame")).toBeNull();
      await expect.element(view.getByRole("group", { name: "Window" })).toBeVisible();
    };
    await resize(1200, "wide");
    await resize(759, "medium");
    await resize(480, "narrow");
    await resize(1200, "wide");
  });

  it("keeps a title bar with the window buttons in a phone-sized native window", async () => {
    vi.stubGlobal("isTauri", true);
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    try {
      // 683 px: half of a 1366 px screen after a Snap, under the 760 px phone threshold.
      await page.viewport(683, 760);
      const view = await render(<Root shell={app} />);
      const controls = view.getByRole("group", { name: "Window" });
      await expect.element(controls).toBeVisible();
      const titleBar = controls.element().closest("[data-tauri-drag-region]");
      expect(titleBar).not.toBeNull();
      expect(titleBar!.getBoundingClientRect().top).toBe(0);
      // The phone frame starts below the title bar and still ends at the bottom of the window.
      const frame = document.querySelector(".tm-phone-frame")!.getBoundingClientRect();
      expect(frame.top).toBeGreaterThanOrEqual(titleBar!.getBoundingClientRect().bottom - 0.5);
      expect(Math.abs(frame.bottom - window.innerHeight)).toBeLessThan(1);
      for (const button of controls.element().querySelectorAll("button")) {
        expect(button.hasAttribute("data-tauri-drag-region")).toBe(false);
      }
    } finally {
      vi.unstubAllGlobals();
      await page.viewport(1200, 760);
    }
  });

  it("shows the name of the selected host in the status titleBar", async () => {
    const hosts = fakeHosts();
    await hosts.saveHost({
      label: "db-prod",
      address: "prompt.test",
      protocol: "telnet",
    });
    const app = shell(fakeSessions, hosts);
    await app.hosts.load();
    app.tabs.connectHost(app.hosts.getSnapshot().view.hosts[0]!);
    await render(<Root shell={app} />);
    await expect.element(bar().getByText("db-prod", { exact: true })).toBeVisible();
    await expect.element(bar().getByText("Local shell", { exact: true })).not.toBeInTheDocument();
    // Back to a local tab.
    app.commands.run("tab.new");
    await expect.element(bar().getByText("Local shell", { exact: true })).toBeVisible();
  });

  it("lists Open start screen, Settings and Quit in the app menu", async () => {
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    const view = await render(<Root shell={app} />);
    await userEvent.click(view.getByRole("button", { name: "tauminus" }));
    const menu = view.getByRole("menu", { name: "App menu" });
    const items = menu.getByRole("menuitem");
    await expect.element(items.nth(0)).toBeVisible();
    const text = (n: number) => items.nth(n).element().textContent;
    expect(text(0)).toContain("Open start screen");
    await expect.element(items.nth(0)).not.toHaveAttribute("aria-disabled");
    expect(text(1)).toContain("Settings");
    expect(text(2)).toContain("Quit");
    // Choosing it shows Start in place of the work area.
    await userEvent.click(items.nth(0));
    await expect.element(view.getByRole("main", { name: "Start" })).toBeVisible();
  });

  it("keeps long palette labels and endpoints readable with keyboard focus", async () => {
    const hosts = fakeHosts();
    const label = "warehouse".repeat(11);
    const address = "storage.".repeat(12) + "example.test";
    await hosts.saveHost({ label, address, protocol: "telnet" });
    const app = shell(fakeSessions, hosts);
    await app.hosts.load();
    app.workspace.newTab(HOME_TERMINAL);
    const view = await render(<Root shell={app} />);
    await userEvent.click(
      view.getByRole("banner").getByRole("button", { name: "Search commands" }),
    );
    const search = view.getByRole("combobox", { name: "Search commands" });
    await expect.element(search).toHaveFocus();
    await userEvent.keyboard("warehouse");
    const result = view.getByRole("option", { name: /Connect to warehouse/u });
    await expect.element(result).toBeVisible();
    for (const text of [label, address]) {
      const part = result.getByText(text, { exact: false }).element();
      expect.soft(part.scrollWidth).toBeLessThanOrEqual(part.clientWidth);
    }
    const field = getComputedStyle(search.element().parentElement!);
    expect(field.outlineStyle).toBe("solid");
    expect(field.borderRadius).toBe("7px");
  });

  it("opens the palette from the header and explains unavailable sync under Settings", async () => {
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    const view = await render(<Root shell={app} />);
    await userEvent.click(
      view.getByRole("banner").getByRole("button", { name: "Search commands" }),
    );
    await expect.element(view.getByRole("dialog", { name: "Command palette" })).toBeVisible();
    const hostTools = view.getByRole("group", { name: "Host tools", exact: true });
    await expect.element(hostTools.getByRole("option", { name: /Open the vault/u })).toBeVisible();
    const syncTitle = "Sync hosts, projects and settings with other devices";
    const settings = view.getByRole("group", { name: "Settings", exact: true });
    const unavailable = "Sync is not available in this window";
    const sync = settings.getByRole("option", { name: `${syncTitle} ${unavailable}`, exact: true });
    await expect.element(sync).toBeVisible();
    await expect.element(sync).toHaveAttribute("aria-disabled", "true");
    await expect.element(sync.getByText(unavailable, { exact: true })).toBeVisible();
    await view.getByRole("combobox", { name: "Search commands" }).fill(syncTitle);
    await userEvent.keyboard("{Enter}");
    await expect.element(view.getByRole("status")).toHaveTextContent(unavailable);
  });

  it("gives the view over the pane the keyboard before a palette command, so Add host goes back to it", async () => {
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    // A view over the work area, as the editor is, that takes the pane's focus.
    const over = document.createElement("textarea");
    over.setAttribute("aria-label", "Edit notes.txt");
    document.body.append(over);
    const uncover = app.coverWorkArea(() => {
      over.focus();
      return true;
    });
    try {
      // The tree docked, as the editor's e2e has it: Add host opens over it.
      const view = await render(
        <div style={{ width: 900, height: 600 }}>
          <Root shell={app} />
        </div>,
      );
      await vi.waitFor(() => expect(dock()).not.toBeNull());
      await userEvent.click(
        view.getByRole("banner").getByRole("button", { name: "Search commands" }),
      );
      await view.getByRole("combobox", { name: "Search commands" }).fill("Add host");
      await userEvent.keyboard("{Enter}");
      const dialog = page.getByRole("dialog", { name: "Add host" });
      await expect.element(dialog).toBeVisible();
      await userEvent.keyboard("{Escape}");
      await expect.element(dialog).not.toBeInTheDocument();
      // Not the header's button that opened the palette.
      await expect.element(page.getByRole("textbox", { name: "Edit notes.txt" })).toHaveFocus();
    } finally {
      uncover();
      over.remove();
    }
  });

  it("opens the tree as a sheet over the rail of a narrow window from hosts.toggle, and saves no choice", async () => {
    const layout = fakeLayout();
    const app = shell(fakeSessions, fakeHosts(), layout);
    app.workspace.newTab(HOME_TERMINAL);
    await render(
      <div style={{ width: 500, height: 600 }}>
        <Root shell={app} />
      </div>,
    );
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("narrow"));
    expect(rail()).not.toBeNull();
    expect(app.commands.run("hosts.toggle")).toEqual({ status: "ran" });
    await vi.waitFor(() => expect(document.querySelector('[aria-label="Sidebar"]')).not.toBeNull());
    expect(app.getState().navSheet).toBe(true);
    // The rail stays docked beside the sheet.
    expect(rail()).not.toBeNull();
    app.commands.run("hosts.toggle");
    await vi.waitFor(() => expect(document.querySelector('[aria-label="Sidebar"]')).toBeNull());
    expect(rail()).not.toBeNull();
    // An import shows the list it adds to, in the sheet, and still saves nothing.
    app.commands.run("hosts.importCsv");
    await vi.waitFor(() => expect(document.querySelector('[aria-label="Sidebar"]')).not.toBeNull());
    expect(app.getState().sidebar).toEqual({ form: "tree", width: 232 });
    expect(layout.saves).toBe(0);
  });

  it("switches a docked sidebar between the tree and the rail from hosts.toggle, and saves the form", async () => {
    const layout = fakeLayout();
    const app = shell(fakeSessions, fakeHosts(), layout);
    app.workspace.newTab(HOME_TERMINAL);
    await render(
      <div style={{ width: 900, height: 600 }}>
        <Root shell={app} />
      </div>,
    );
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("medium"));
    expect(dock()).not.toBeNull();
    expect(rail()).toBeNull();
    app.commands.run("hosts.toggle");
    await vi.waitFor(() => expect(dock()).toBeNull());
    // The sidebar never disappears: the rail takes the tree's place.
    expect(rail()).not.toBeNull();
    expect(document.querySelector('[aria-label="Sidebar"]')).toBeNull();
    await vi.waitFor(async () =>
      expect(await layout.sidebar()).toEqual({ form: "rail", width: 232 }),
    );
    app.commands.run("hosts.importCsv");
    await vi.waitFor(() => expect(dock()).not.toBeNull());
    expect(rail()).toBeNull();
    expect(app.getState().navSheet).toBe(false);
    await vi.waitFor(async () =>
      expect(await layout.sidebar()).toEqual({ form: "tree", width: 232 }),
    );
  });

  for (const theme of ["light", "dark"] as const) {
    it(`sizes independent notifications above the status bar in ${theme}`, async () => {
      setTheme(theme);
      const app = shell();
      const message = "VS Code preview · dev-box · /home/vinh/synapse";
      app.toast(message);
      await app.windowLayout.resetLayout();
      const view = await render(<Root shell={app} />);
      const stack = view.getByRole("region", { name: "Notifications" });
      const info = stack.getByRole("status").filter({ hasText: message });
      const ok = stack.getByRole("status").filter({ hasText: "Layout reset." });
      await expect.element(ok).toBeVisible();
      await document.fonts.ready;
      await Promise.all(
        stack
          .element()
          .getAnimations({ subtree: true })
          .map((animation) => animation.finished),
      );
      const first = info.element().getBoundingClientRect();
      const second = ok.element().getBoundingClientRect();
      expect([Math.round(first.width), first.height]).toEqual([315, 36]);
      expect([Math.round(second.width), second.height]).toEqual([137, 36]);
      expect(first.right).toBe(second.right);
      expect(second.top - first.bottom).toBe(8);
      expect(bar().element().getBoundingClientRect().top - second.bottom).toBe(8);
      expect(info.element().firstElementChild?.tagName).toBe("SPAN");
      expect(getComputedStyle(ok.element()).borderRadius).toBe("7px");
      expect(getComputedStyle(ok.element()).borderTopWidth).toBe("0px");
      const check = ok.element().querySelector("svg")!;
      expect(check.getBoundingClientRect().width).toBe(14);
      expect(getComputedStyle(check).color).toBe(
        getComputedStyle(ok.getByRole("button").element()).color,
      );
    });
  }

  it("keeps persistent errors through both queue overflows and reachable in a short window", async ({
    onTestFinished,
  }) => {
    const { innerWidth, innerHeight } = window;
    vi.stubEnv("VITE_TAUMINUS_PHONE_LAYOUT", undefined);
    onTestFinished(async () => {
      vi.unstubAllEnvs();
      await page.viewport(innerWidth, innerHeight);
    });
    await page.viewport(480, 320);
    const app = shell();
    app.toast("Save failed. Retry.", { kind: "error" });
    for (let i = 0; i < 5; ++i) app.toast("Queued " + i);
    const view = await render(<Root shell={app} />);
    const stack = view.getByRole("region", { name: "Notifications" });
    const alert = stack.getByRole("alert");
    await expect.element(alert).toHaveTextContent("Save failed. Retry.");
    for (let i = 0; i < 5; ++i) app.toast("Long " + i + "w".repeat(240));
    await expect.element(stack.getByText(/^Long 4/u)).toBeVisible();
    await expect.element(alert).toBeInTheDocument();
    const region = alert.element().parentElement!;
    expect(region.scrollHeight).toBeGreaterThan(region.clientHeight);
    expect(region.getBoundingClientRect().top).toBeGreaterThanOrEqual(0);
    const close = alert.getByRole("button", { name: "Dismiss" });
    close.element().focus();
    await expect.element(close).toHaveFocus();
    expect(close.element().getBoundingClientRect().top).toBeGreaterThanOrEqual(0);
    await userEvent.keyboard("{Enter}");
    await expect.element(alert).not.toBeInTheDocument();
  });

  it("announces a queued save failure with recovery and later succeeds", async () => {
    const layout = fakeLayout();
    const app = shell(fakeSessions, fakeHosts(), layout);
    layout.fail(true);
    await app.windowLayout.resetLayout();
    const view = await render(<Root shell={app} />);
    const stack = view.getByRole("region", { name: "Notifications" });
    const alert = stack.getByRole("alert");
    await expect
      .element(alert)
      .toHaveTextContent(
        "Layout reset until restart. Some sizes could not be saved. Choose Reset layout again to retry.",
      );
    expect(alert.element().querySelector("svg")).not.toBeNull();
    layout.fail(false);
    await app.windowLayout.resetLayout();
    await expect.element(stack.getByRole("status")).toHaveTextContent("Layout reset.");
    await alert.getByRole("button", { name: "Dismiss" }).click();
    await expect.element(alert).not.toBeInTheDocument();
    await expect.element(stack.getByRole("status")).toBeVisible();
  });

  it("resets the layout from the sidebar's More menu, confirms the reset, and keeps the tabs", async () => {
    setTheme("light");
    const layout = fakeLayout();
    const app = shell(fakeSessions, fakeHosts(), layout);
    app.workspace.newTab(HOME_TERMINAL);
    app.workspace.newTab(HOME_TERMINAL);
    app.windowLayout.setSidebar({ form: "tree", width: 380 });
    app.windowLayout.setInspectorWidth(420);
    const view = await render(
      <div style={{ width: 1400, height: 700 }}>
        <Root shell={app} />
      </div>,
    );
    app.commands.run("layout.reset");
    await expect
      .element(view.getByRole("status").filter({ hasText: "Layout reset" }))
      .toHaveTextContent("Layout reset.");
    expect(app.getState().sidebar).toEqual({ form: "tree", width: 232 });
    expect(app.getState().inspectorWidth).toBe(248);
    expect(app.workspace.getSnapshot().tabs).toHaveLength(2);
    await vi.waitFor(async () =>
      expect(await layout.sidebar()).toEqual({ form: "tree", width: 232 }),
    );
  });

  it("keeps an open host editor and its text through every layout change", async () => {
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    const box = (width: number) => (
      <div style={{ width, height: 700 }}>
        <Root shell={app} />
      </div>
    );
    const view = await render(box(820));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("medium"));
    await userEvent.click(view.getByRole("button", { name: "Add host" }));
    await vi.waitFor(() => expect(name()).not.toBeNull());
    await userEvent.type(view.getByRole("textbox", { name: "Name", exact: true }), "db-prod");
    await userEvent.type(view.getByRole("textbox", { name: "Host name or IP" }), "10.0.0.5");
    const addr = view.getByRole("textbox", { name: "Host name or IP" }).element();

    await view.rerender(box(740));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("narrow"));
    // Add host is over the whole window: it stays modal and filled as the tree goes.
    expect(name()?.value).toBe("db-prod");
    expect(modal()).not.toBeNull();

    await view.rerender(box(1200));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("wide"));
    expect(name()?.value).toBe("db-prod");
    expect(modal()).not.toBeNull();
    // The caret is still in the host name: more keys land there, and Name is untouched.
    expect(document.activeElement).toBe(addr);
    await userEvent.keyboard("0");
    expect(addr instanceof HTMLInputElement && addr.value).toBe("10.0.0.50");
    expect(name()?.value).toBe("db-prod");
  });

  it("keeps the host search text through every layout change, in both directions", async () => {
    const app = shell();
    app.workspace.newTab(HOME_TERMINAL);
    const box = (width: number) => (
      <div style={{ width, height: 700 }}>
        <Root shell={app} />
      </div>
    );
    const view = await render(box(1200));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("wide"));
    // The search field shows once it is picked from the Hosts menu.
    await userEvent.click(view.getByRole("button", { name: "More host actions" }));
    await userEvent.click(view.getByRole("menuitem", { name: "Search hosts" }));
    await userEvent.type(view.getByRole("searchbox", { name: "Search hosts" }), "web");
    for (const [width, mode] of [
      [820, "medium"],
      [500, "narrow"],
      [820, "medium"],
      [1200, "wide"],
    ] as const) {
      // oxlint-disable-next-line no-await-in-loop -- each resize settles before the next
      await view.rerender(box(width));
      // oxlint-disable-next-line no-await-in-loop -- see above
      await vi.waitFor(() => expect(app.getState().frameMode).toBe(mode));
      if (mode === "narrow") app.windowLayout.setNavSheet(true);
      // oxlint-disable-next-line no-await-in-loop -- see above
      await vi.waitFor(() => expect(query()).toBe("web"));
    }
  });

  it("keeps a rail flyout open and inside the window as the window turns narrow and back", async () => {
    const app = shell();
    app.windowLayout.setSidebar({ form: "rail", width: 256 });
    app.workspace.newTab(HOME_TERMINAL);
    const box = (width: number) => (
      <div style={{ width, height: 700 }}>
        <Root shell={app} />
      </div>
    );
    const view = await render(box(1200));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("wide"));
    const local = view
      .getByRole("navigation", { name: "Hosts (collapsed)" })
      .getByRole("button", { name: "This computer, local" });
    await userEvent.click(local);
    const flyout = view.getByRole("dialog", { name: "This computer projects and tabs" });
    await expect.element(flyout).toBeVisible();
    const inside = async () => {
      const el = flyout.element();
      await Promise.all(el.getAnimations().map((a) => a.finished));
      const at = el.getBoundingClientRect();
      expect(at.left).toBeGreaterThanOrEqual(8);
      expect(at.right).toBeLessThanOrEqual(window.innerWidth - 8 + 0.5);
    };
    for (const [width, mode] of [
      [740, "narrow"],
      [1200, "wide"],
    ] as const) {
      // oxlint-disable-next-line no-await-in-loop -- each resize settles before the next
      await view.rerender(box(width));
      // oxlint-disable-next-line no-await-in-loop -- see above
      await vi.waitFor(() => expect(app.getState().frameMode).toBe(mode));
      // oxlint-disable-next-line no-await-in-loop -- see above
      await expect.element(flyout).toBeVisible();
      // oxlint-disable-next-line no-await-in-loop -- see above
      await inside();
      expect(local.element().getAttribute("aria-expanded")).toBe("true");
    }
    await userEvent.keyboard("{Escape}");
    await vi.waitFor(() => expect(document.activeElement).toBe(local.element()));
  });

  it("gives the tree the keyboard when Pin on a flyout is pressed by key", async () => {
    const app = shell();
    app.windowLayout.setSidebar({ form: "rail", width: 256 });
    app.workspace.newTab(HOME_TERMINAL);
    const view = await render(
      <div style={{ width: 1200, height: 700 }}>
        <Root shell={app} />
      </div>,
    );
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("wide"));
    await userEvent.click(
      view
        .getByRole("navigation", { name: "Hosts (collapsed)" })
        .getByRole("button", { name: "This computer, local" }),
    );
    const flyout = view.getByRole("dialog", { name: "This computer projects and tabs" });
    const pin = flyout.getByRole("button", { name: "Pin sidebar open" });
    pin.element().focus();
    await userEvent.keyboard("{Enter}");
    await vi.waitFor(() => expect(dock()).not.toBeNull());
    expect(rail()).toBeNull();
    // The search field shows only when asked for, so the tree's current row takes the keyboard.
    await vi.waitFor(() => expect(document.activeElement?.getAttribute("role")).toBe("treeitem"));
  });

  it("runs hosts.toggle from a key pressed inside a flyout, and the flyout gives way", async () => {
    const app = shell();
    app.windowLayout.setSidebar({ form: "rail", width: 256 });
    app.workspace.newTab(HOME_TERMINAL);
    const box = (width: number) => (
      <div style={{ width, height: 700 }}>
        <Root shell={app} />
      </div>
    );
    const view = await render(box(1200));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("wide"));
    const local = () =>
      view
        .getByRole("navigation", { name: "Hosts (collapsed)" })
        .getByRole("button", { name: "This computer, local" });
    await userEvent.click(local());
    await vi.waitFor(() => expect(openFlyout()?.contains(document.activeElement)).toBe(true));
    await userEvent.keyboard("{Control>}{Shift>}H{/Shift}{/Control}");
    // The docked sidebar turns into the tree; the rail and its flyout go.
    await vi.waitFor(() => expect(dock()).not.toBeNull());
    expect(openFlyout()).toBeNull();
    expect(app.getState().sidebar.form).toBe("tree");

    // In a narrow window the toggle opens the tree's sheet in the flyout's place.
    app.windowLayout.setSidebar({ form: "rail", width: 256 });
    await view.rerender(box(700));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("narrow"));
    await userEvent.click(local());
    await vi.waitFor(() => expect(openFlyout()?.contains(document.activeElement)).toBe(true));
    await userEvent.keyboard("{Control>}{Shift>}H{/Shift}{/Control}");
    await vi.waitFor(() => expect(app.getState().navSheet).toBe(true));
    await vi.waitFor(() => expect(openFlyout()).toBeNull());
  });

  it("closes the sheet when the window widens past narrow, and the rail's form holds", async () => {
    const app = shell();
    app.windowLayout.setSidebar({ form: "rail", width: 256 });
    app.workspace.newTab(HOME_TERMINAL);
    const box = (width: number) => (
      <div style={{ width, height: 700 }}>
        <Root shell={app} />
      </div>
    );
    const view = await render(box(500));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("narrow"));
    app.commands.run("hosts.toggle");
    await vi.waitFor(() => expect(document.querySelector('[aria-label="Sidebar"]')).not.toBeNull());
    await view.rerender(box(1200));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("wide"));
    await vi.waitFor(() => expect(document.querySelector('[aria-label="Sidebar"]')).toBeNull());
    expect(app.getState().navSheet).toBe(false);
    expect(rail()).not.toBeNull();
    expect(dock()).toBeNull();
  });

  it("keeps Add host and the rail in place when a narrow window widens", async () => {
    const app = shell();
    app.windowLayout.setSidebar({ form: "rail", width: 256 });
    app.workspace.newTab(HOME_TERMINAL);
    const box = (width: number) => (
      <div style={{ width, height: 700 }}>
        <Root shell={app} />
      </div>
    );
    const view = await render(box(1200));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("wide"));
    expect(dock()).toBeNull();
    expect(rail()).not.toBeNull();

    await view.rerender(box(740));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("narrow"));
    // The dialog belongs to the window, independent of the sidebar.
    await userEvent.click(
      view.getByRole("navigation", { name: "Hosts (collapsed)" }).getByRole("button", {
        name: "Add host",
      }),
    );
    await vi.waitFor(() => expect(name()).not.toBeNull());
    expect(document.querySelector('[aria-label="Sidebar"]')).toBeNull();
    expect(rail()).not.toBeNull();
    await userEvent.type(view.getByRole("textbox", { name: "Name", exact: true }), "db-prod");
    await userEvent.type(view.getByRole("textbox", { name: "Host name or IP" }), "10.0.0.5");
    const addr = view.getByRole("textbox", { name: "Host name or IP" }).element();

    await view.rerender(box(1200));
    await vi.waitFor(() => expect(app.getState().frameMode).toBe("wide"));
    expect(dock()).toBeNull();
    expect(rail()).not.toBeNull();
    expect(name()?.value).toBe("db-prod");
    expect(modal()).not.toBeNull();
    expect(document.activeElement).toBe(addr);
    await userEvent.keyboard("0");
    expect(addr instanceof HTMLInputElement && addr.value).toBe("10.0.0.50");
    expect(name()?.value).toBe("db-prod");

    // Closing a dirty form still asks before discarding its values.
    await userEvent.keyboard("{Escape}");
    await userEvent.click(view.getByRole("button", { name: "Discard" }));
    await vi.waitFor(() => expect(dock()).toBeNull());
    expect(rail()).not.toBeNull();
    expect(app.getState().sidebar.form).toBe("rail");
  });
});
