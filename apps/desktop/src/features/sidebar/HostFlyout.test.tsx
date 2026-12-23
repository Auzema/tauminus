// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import type { HostNode } from "@/features/hosts/host-tree.ts";
import type { ProjectView } from "@/ipc/index.ts";

import { HostFlyout, type HostFlyoutProps } from "./HostFlyout.tsx";

const web: HostNode = { id: "web", label: "web", saved: undefined, prod: false };

afterEach(async () => {
  // The default viewport of the browser tests.
  await page.viewport(414, 896);
});

function opener(top: number): HTMLButtonElement {
  const button = document.createElement("button");
  button.textContent = "web";
  Object.assign(button.style, { position: "fixed", left: "0px", top: `${top}px`, width: "60px" });
  document.body.append(button);
  return button;
}

async function show(props: Partial<HostFlyoutProps> & { opener: HTMLElement }) {
  const onClose = vi.fn<(refocus: boolean) => void>();
  const view = await render(
    <HostFlyout
      host={web}
      entries={[]}
      activeTab={undefined}
      selectedProject={undefined}
      projectsNote={undefined}
      titleOf={() => ""}
      onPickProject={() => {}}
      onPickTab={() => {}}
      onPin={() => {}}
      onClose={onClose}
      {...props}
    />,
  );
  return { view, onClose };
}

const dialog = () => document.querySelector<HTMLElement>(".tm-flyout");

async function box(): Promise<DOMRect> {
  const el = dialog();
  if (!el) throw new Error("no flyout");
  await Promise.all(el.getAnimations().map((a) => a.finished));
  return el.getBoundingClientRect();
}

/** An element's computed fill. */
const fill = (el: Element) => getComputedStyle(el).backgroundColor;

/** The whole row, name and More button, holding the button named `name`. */
const item = (name: string) =>
  page
    .getByRole("button", { name, exact: true })
    .element()
    .closest<HTMLElement>("[data-flyout-item]")!;

describe("HostFlyout", () => {
  it("says a host with nothing to list has no projects or tabs, and keeps focus inside", async () => {
    const button = opener(100);
    try {
      await show({ opener: button });
      await expect
        .element(page.getByRole("dialog", { name: "web projects and tabs" }))
        .toBeVisible();
      await expect.element(page.getByText("No projects or tabs on web.")).toBeVisible();
      // No row to start on: the dialog itself takes focus, and Tab stays inside.
      expect(document.activeElement).toBe(dialog());
      await userEvent.keyboard("{Tab}");
      expect(dialog()?.contains(document.activeElement)).toBe(true);
      await userEvent.keyboard("{Tab}");
      expect(dialog()?.contains(document.activeElement)).toBe(true);
    } finally {
      button.remove();
    }
  });

  it("asks for focus back on Escape and not on a press outside", async () => {
    const button = opener(100);
    try {
      const { onClose } = await show({ opener: button });
      document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
      expect(onClose).toHaveBeenLastCalledWith(false);
      // A press on its own button is the button's to handle.
      button.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
      expect(onClose).toHaveBeenCalledTimes(1);
      dialog()?.focus();
      await userEvent.keyboard("{Escape}");
      expect(onClose).toHaveBeenLastCalledWith(true);
    } finally {
      button.remove();
    }
  });

  it("closes, without asking for focus back, when the keyboard moves outside it", async () => {
    const button = opener(100);
    const other = document.createElement("button");
    other.textContent = "elsewhere";
    document.body.append(other);
    try {
      const { onClose } = await show({ opener: button });
      expect(dialog()?.contains(document.activeElement)).toBe(true);
      // Back to its own button is not away: the button handles that.
      button.focus();
      expect(onClose).not.toHaveBeenCalled();
      dialog()?.focus();
      other.focus();
      expect(onClose).toHaveBeenCalledExactlyOnceWith(false);
    } finally {
      button.remove();
      other.remove();
    }
  });

  it("moves left over the rail in a window too narrow for it beside the rail", async () => {
    // Rail 60 + gap 6 + flyout 280 + edge 8 is 354 px; these windows are narrower.
    for (const width of [340, 280]) {
      // oxlint-disable-next-line no-await-in-loop -- one window size at a time
      await page.viewport(width, 600);
      const button = opener(100);
      try {
        // oxlint-disable-next-line no-await-in-loop -- see above
        const { view } = await show({ opener: button });
        // oxlint-disable-next-line no-await-in-loop -- see above
        const at = await box();
        expect(at.left).toBeGreaterThanOrEqual(8 - 0.5);
        expect(at.right).toBeLessThanOrEqual(width - 8 + 0.5);
        // oxlint-disable-next-line no-await-in-loop -- see above
        await view.unmount();
      } finally {
        button.remove();
      }
    }
  });

  it("stays inside the window as the window shrinks", async () => {
    await page.viewport(1000, 700);
    const button = opener(600);
    try {
      await show({ opener: button });
      let at = await box();
      expect(at.bottom).toBeLessThanOrEqual(700 - 8 + 0.5);
      await page.viewport(1000, 300);
      await vi.waitFor(async () => {
        at = await box();
        expect(at.bottom).toBeLessThanOrEqual(300 - 8 + 0.5);
      });
      expect(at.top).toBeGreaterThanOrEqual(8);
      // Its height never runs past the window either.
      expect(at.height).toBeLessThanOrEqual(300 - 16 + 0.5);
    } finally {
      button.remove();
    }
  });

  it("stays inside the window as its content grows with the same entries", async () => {
    await page.viewport(1000, 700);
    const button = opener(600);
    const flyout = (note: string | undefined) => (
      <HostFlyout
        host={web}
        opener={button}
        entries={[]}
        activeTab={undefined}
        selectedProject={undefined}
        projectsNote={note}
        titleOf={() => ""}
        onPickProject={() => {}}
        onPickTab={() => {}}
        onPin={() => {}}
        onClose={() => {}}
      />
    );
    try {
      const view = await render(flyout(undefined));
      const before = await box();
      expect(before.bottom).toBeLessThanOrEqual(700 - 8 + 0.5);
      // A retried load that fails again with a long error: the entry count
      // and the window stay the same, only the flyout gets taller.
      await view.rerender(flyout("Could not load projects: connection reset. ".repeat(12)));
      await vi.waitFor(async () => {
        const at = await box();
        expect(at.height).toBeGreaterThan(before.height + 100);
        expect(at.bottom).toBeLessThanOrEqual(700 - 8 + 0.5);
      });
    } finally {
      button.remove();
    }
  });

  const home: ProjectView = {
    id: "home",
    name: "Home",
    path: "/home/me",
    host: "web",
    hostKnown: true,
    home: true,
    order: 0,
    origin: { kind: "manual" },
  };
  const shell = { id: "t1", host: "web", project: "home" };
  const clear = "rgba(0, 0, 0, 0)";

  it("fills only the tab that shows, not its project as well", async () => {
    await page.viewport(1000, 700);
    const button = opener(100);
    try {
      await show({
        opener: button,
        entries: [{ kind: "project", project: home, tabs: [shell] }],
        selectedProject: "home",
        activeTab: "t1",
        titleOf: () => "zsh",
        renderProjectMenu: () => null,
        renderTabMenu: () => null,
      });
      await userEvent.unhover(page.getByRole("dialog"));
      await expect.poll(() => fill(item("zsh"))).not.toBe(clear);
      expect(fill(item("Home"))).toBe(clear);
    } finally {
      button.remove();
    }
  });

  it("fills its project when no tab of it shows", async () => {
    await page.viewport(1000, 700);
    const button = opener(100);
    try {
      await show({
        opener: button,
        entries: [{ kind: "project", project: home, tabs: [shell] }],
        selectedProject: "home",
        activeTab: undefined,
        titleOf: () => "zsh",
        renderProjectMenu: () => null,
        renderTabMenu: () => null,
      });
      await userEvent.unhover(page.getByRole("dialog"));
      await expect.poll(() => fill(item("Home"))).not.toBe(clear);
      expect(fill(item("zsh"))).toBe(clear);
    } finally {
      button.remove();
    }
  });

  it("rings the focused row only after a key, around the row and its More button", async () => {
    await page.viewport(1000, 700);
    const button = opener(100);
    const root = document.documentElement;
    try {
      // Opened by a press: the row takes focus with no ring.
      root.toggleAttribute("data-pointer-focus", true);
      await show({
        opener: button,
        entries: [{ kind: "project", project: home, tabs: [shell] }],
        selectedProject: "home",
        activeTab: "t1",
        titleOf: () => "zsh",
        renderProjectMenu: () => null,
        renderTabMenu: () => null,
      });
      const row = page.getByRole("button", { name: "zsh", exact: true }).element();
      expect(document.activeElement).toBe(row);
      expect(getComputedStyle(item("zsh")).outlineStyle).toBe("none");
      expect(getComputedStyle(row).outlineStyle).toBe("none");
      // A key shows the ring, on the whole item and not on the name alone.
      root.removeAttribute("data-pointer-focus");
      await userEvent.keyboard("{ArrowUp}");
      await userEvent.keyboard("{ArrowDown}");
      expect(document.activeElement).toBe(row);
      await expect.poll(() => getComputedStyle(item("zsh")).outlineStyle).toBe("solid");
      expect(getComputedStyle(row).outlineStyle).toBe("none");
    } finally {
      root.removeAttribute("data-pointer-focus");
      button.remove();
    }
  });

  it("fills a project row as one while the pointer moves from its name to its More button", async () => {
    await page.viewport(1000, 700);
    const button = opener(100);
    const docs: ProjectView = {
      id: "docs",
      name: "Docs",
      path: "/work/docs",
      host: "web",
      hostKnown: true,
      home: false,
      order: 0,
      origin: { kind: "manual" },
    };
    try {
      await show({
        opener: button,
        entries: [{ kind: "project", project: docs, tabs: [] }],
        renderProjectMenu: () => null,
      });
      const name = page.getByRole("button", { name: "Docs", exact: true });
      const more = page.getByRole("button", { name: "More actions for Docs" });
      const row = () => name.element().closest<HTMLElement>("[data-flyout-item]")!;
      await userEvent.unhover(name);
      await expect.poll(() => fill(row())).toBe(clear);
      await name.hover();
      await expect.poll(() => fill(row())).not.toBe(clear);
      const hovered = fill(row());
      expect(fill(name.element())).toBe(clear);
      await more.hover();
      // The same one fill: no idle look, and no box inside the row.
      await expect.poll(() => fill(row())).toBe(hovered);
      expect(fill(name.element())).toBe(clear);
      expect(fill(more.element())).toBe(clear);
    } finally {
      button.remove();
    }
  });
});
