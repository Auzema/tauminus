// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { useRef, useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { resetTheme, setTheme } from "@/design/test-support.tsx";

import { type SidebarLayout } from "@/features/sidebar/sidebar-layout.ts";

import { Frame, type FrameProps } from "./Frame.tsx";
import { INSPECTOR_WIDTH, MAIN_MIN, SIDEBAR_WIDTH } from "./frame.ts";
import { WindowControls } from "./WindowControls.tsx";

afterEach(resetTheme);

function frame(over: Partial<FrameProps> = {}): FrameProps {
  return {
    sidebar: <nav aria-label="Hosts">hosts</nav>,
    rail: <nav aria-label="Hosts (collapsed)">rail</nav>,
    children: <div>work</div>,
    status: { kind: "local" },
    sidebarLayout: { form: "tree", width: 256 },
    onSidebarLayoutChange: () => {},
    menu: [],
    onSearch: () => {},
    navSheet: false,
    onNavSheetChange: () => {},
    ...over,
  };
}

const DRAG_REGION = "data-tauri-drag-region";

/** Tauri's drag script's clickable elements: a press on one never drags. */
const clickable = (el: HTMLElement) =>
  ["A", "BUTTON", "INPUT", "SELECT", "TEXTAREA", "LABEL", "SUMMARY"].includes(el.tagName) ||
  (el.hasAttribute("contenteditable") && el.getAttribute("contenteditable") !== "false") ||
  (el.hasAttribute("tabindex") && el.getAttribute("tabindex") !== "-1") ||
  ["button", "link", "menuitem", "tab", "checkbox", "radio", "switch", "option"].includes(
    el.getAttribute("role") ?? "",
  );

/**
 * Whether a left press at (x, y) starts a window drag, by the rule of
 * Tauri 2.13's drag script (`tauri/src/window/scripts/drag.js`): walk up from
 * the element pressed; a clickable element with no drag attribute stops it,
 * and a bare attribute counts only on the element pressed itself.
 */
function dragsAt(x: number, y: number): boolean {
  const pressed = document.elementFromPoint(x, y);
  for (let el = pressed; el; el = el.parentElement) {
    if (!(el instanceof HTMLElement)) continue;
    const attr = el.getAttribute(DRAG_REGION);
    if (clickable(el) && attr === null) return false;
    if (attr === null) continue;
    if (attr === "false") return false;
    if (attr === "deep") return true;
    if (attr === "" || attr === "true") return el === pressed;
  }
  return false;
}

const currentMode = () =>
  document.querySelector("[data-frame-mode]")?.getAttribute("data-frame-mode");

/** A frame that keeps its sheet and sidebar state, as the shell does. */
function Harness(props: Partial<FrameProps>) {
  const [sheet, setSheet] = useState(false);
  const [layout, setLayout] = useState<SidebarLayout>(
    props.sidebarLayout ?? { form: "tree", width: 256 },
  );
  const [inspectorWidth, setInspectorWidth] = useState(props.inspectorWidth ?? INSPECTOR_WIDTH);
  return (
    <Frame
      {...frame(props)}
      navSheet={sheet}
      onNavSheetChange={setSheet}
      sidebarLayout={layout}
      onSidebarLayoutChange={(next) => {
        props.onSidebarLayoutChange?.(next);
        setLayout(next);
      }}
      inspectorWidth={inspectorWidth}
      onInspectorWidthChange={(next) => {
        props.onInspectorWidthChange?.(next);
        setInspectorWidth(next);
      }}
    />
  );
}

const tree = () => document.querySelector('nav[aria-label="Hosts"]');
const rail = () => document.querySelector('nav[aria-label="Hosts (collapsed)"]');
/** The docked tree's width: the width of the slot that holds it. */
const treeWidth = () => tree()?.parentElement?.parentElement?.getBoundingClientRect().width;
const edge = () => document.querySelector<HTMLElement>("hr.tm-sidebar-edge");

/** Sends a pointer event to the sidebar's edge at `x` px from the body's left. */
function pointer(type: string, x: number, pointerId = 1) {
  const el = edge();
  if (!el) throw new Error("no sidebar edge");
  const left = el.parentElement?.getBoundingClientRect().left ?? 0;
  el.dispatchEvent(
    new PointerEvent(type, {
      bubbles: true,
      cancelable: true,
      pointerId,
      pointerType: "mouse",
      button: 0,
      buttons: type === "pointerup" ? 0 : 1,
      clientX: left + x,
      clientY: 100,
    }),
  );
}

/** Renders the frame in a box `width` px wide; the body measures that box. */
async function at(width: number, props: Partial<FrameProps> = {}) {
  setTheme("light");
  const view = await render(
    <div style={{ width, height: 600 }}>
      <Harness {...props} />
    </div>,
  );
  return { view, mode: currentMode };
}

/** Window controls for `platform`, which do nothing when pressed. */
const controls = (platform: "mac" | "other") => (
  <WindowControls
    platform={platform}
    minimizeBehavior="taskbar"
    closeBehavior="tray"
    maximized={false}
    onMinimize={() => {}}
    onToggleMaximize={() => {}}
    onClose={() => {}}
  />
);

describe("Frame", () => {
  it("reports wide at sidebar + inspector + 520 px, medium at sidebar + 520 px, narrow below", async () => {
    const wide = SIDEBAR_WIDTH + INSPECTOR_WIDTH + MAIN_MIN;
    const medium = SIDEBAR_WIDTH + MAIN_MIN;
    for (const [width, expected] of [
      [wide, "wide"],
      [wide - 1, "medium"],
      [medium, "medium"],
      [medium - 1, "narrow"],
    ] as const) {
      // oxlint-disable-next-line no-await-in-loop -- each width renders on its own
      const { view, mode } = await at(width);
      // oxlint-disable-next-line no-await-in-loop -- see above
      await vi.waitFor(() => expect(mode()).toBe(expected));
      // oxlint-disable-next-line no-await-in-loop -- see above
      await view.unmount();
    }
  });

  it("lays out the header as the UI reference does, with no workspace text between its controls", async () => {
    const { view } = await at(1400, {
      inspector: <aside aria-label="Inspector">files</aside>,
    });
    const header = view.getByRole("banner").element();
    const names = [...header.querySelectorAll("button")].map(
      (b) => b.getAttribute("aria-label") ?? b.textContent?.trim(),
    );
    expect(names).toEqual(["Collapse sidebar", "tauminus", "Search commands", "Hide Inspector"]);
    // Every visible word in the header belongs to one of its controls.
    const loose = [...header.childNodes].filter(
      (n) =>
        !(n instanceof HTMLElement && n.querySelector("button, [role=menu]")) &&
        !(n instanceof HTMLButtonElement) &&
        (n.textContent ?? "").trim() !== "",
    );
    expect(loose).toEqual([]);
  });

  it("puts the macOS traffic lights at the title bar's left edge and nothing on the right", async () => {
    const { view } = await at(1400, {
      platform: "mac",
      inspector: <aside aria-label="Inspector">files</aside>,
      windowControls: controls("mac"),
    });
    const header = view.getByRole("banner").element();
    const names = [...header.querySelectorAll("button")].map(
      (b) => b.getAttribute("aria-label") ?? b.textContent?.trim(),
    );
    expect(names).toEqual([
      "Close to tray",
      "Minimize",
      "Maximize",
      "Collapse sidebar",
      "tauminus",
      "Search commands",
      "Hide Inspector",
    ]);
    const lights = [...header.querySelectorAll<HTMLElement>(".tm-tl")];
    expect(lights.map((l) => Math.round(l.getBoundingClientRect().width))).toEqual([12, 12, 12]);
    const [firstLight, , lastLight] = lights;
    if (!firstLight || !lastLight) throw new Error("the title bar has no lights");
    expect(getComputedStyle(firstLight).backgroundColor).toBe("rgb(255, 95, 87)");
    // The toggle's glyph sits 14 px from the last light and from the logo.
    const glyph = header.querySelector("button[aria-label='Collapse sidebar'] svg")!;
    const logo = header.querySelector("img")!;
    const g = glyph.getBoundingClientRect();
    expect(Math.round(g.left - lastLight.getBoundingClientRect().right)).toBe(14);
    expect(Math.round(logo.getBoundingClientRect().left - g.right)).toBe(14);
    await view.unmount();

    // Windows keeps its caption buttons at the right, after Inspector.
    const win = await at(1400, {
      platform: "other",
      inspector: <aside aria-label="Inspector">files</aside>,
      windowControls: controls("other"),
    });
    const last = [...win.view.getByRole("banner").element().querySelectorAll("button")].map((b) =>
      b.getAttribute("aria-label"),
    );
    expect(last.slice(-3)).toEqual(["Minimize", "Maximize", "Close to tray"]);
    expect(last[0]).toBe("Collapse sidebar");
    const bar = win.view.getByRole("banner").element().getBoundingClientRect();
    const close = win.view
      .getByRole("button", { name: "Close to tray" })
      .element()
      .getBoundingClientRect();
    expect(close.right).toBe(bar.right);
    expect(close.top).toBe(bar.top);
    expect(close.height).toBe(bar.height);
    expect(close.width).toBe(46);
  });

  it("draws no line between the title bar, sidebar, work area, Inspector and status bar", async () => {
    const { view } = await at(1400, { inspector: <aside aria-label="Inspector">files</aside> });
    const surface = getComputedStyle(view.getByRole("banner").element()).backgroundColor;
    for (const el of [
      view.getByRole("banner").element(),
      view.getByRole("contentinfo", { name: "Status bar" }).element(),
      document.querySelector("main")!,
    ]) {
      const style = getComputedStyle(el);
      expect(style.backgroundColor).toBe(surface);
      for (const side of ["Top", "Right", "Bottom", "Left"] as const) {
        expect(style[`border${side}Width`]).toBe("0px");
      }
    }
    const search = view.getByRole("button", { name: "Search commands" }).element();
    expect(search.getBoundingClientRect().height).toBe(28);
    expect(search.getBoundingClientRect().width).toBeGreaterThanOrEqual(280);
    expect(getComputedStyle(search).fontSize).toBe("12px");
  });

  it("aligns the sidebar toggle with the rail's icons when the sidebar is the rail", async () => {
    const { view } = await at(1400, { sidebarLayout: { form: "rail", width: 256 } });
    const toggle = view.getByRole("button", { name: "Expand sidebar" }).element();
    const t = toggle.getBoundingClientRect();
    // The rail slot: the docked column the rail fills.
    const railBox = rail()!.parentElement!.getBoundingClientRect();
    expect(Math.round(t.left + t.width / 2)).toBe(Math.round(railBox.left + railBox.width / 2));
  });

  it("centres the search button in the header, wide and narrow", async () => {
    for (const width of [1400, 600]) {
      // oxlint-disable-next-line no-await-in-loop -- each width renders on its own
      const { view } = await at(width);
      const header = view.getByRole("banner").element().getBoundingClientRect();
      const search = view
        .getByRole("button", { name: "Search commands" })
        .element()
        .getBoundingClientRect();
      expect(
        Math.abs(search.left + search.width / 2 - (header.left + header.width / 2)),
      ).toBeLessThan(1);
      expect(
        Math.abs(search.top + search.height / 2 - (header.top + header.height / 2)),
      ).toBeLessThan(1);
      expect(search.width).toBeGreaterThanOrEqual(width === 1400 ? 220 : 0);
      // oxlint-disable-next-line no-await-in-loop -- see above
      await view.unmount();
    }
  });

  it("moves the window from the header's empty space and never from a control in it", async () => {
    // Within the 1280 px test viewport, so every point can be hit-tested.
    for (const width of [1200, 600]) {
      // oxlint-disable-next-line no-await-in-loop -- each width renders on its own
      const { view } = await at(width, {
        inspector: <aside aria-label="Inspector">files</aside>,
        windowControls: (
          <WindowControls
            minimizeBehavior="taskbar"
            closeBehavior="tray"
            maximized={false}
            onMinimize={() => {}}
            onToggleMaximize={() => {}}
            onClose={() => {}}
          />
        ),
      });
      const header = view.getByRole("banner").element();
      const spacer = header.querySelector(":scope > [aria-hidden]");
      expect(header.hasAttribute(DRAG_REGION)).toBe(true);
      expect(spacer?.hasAttribute(DRAG_REGION)).toBe(true);

      const buttons = [...header.querySelectorAll("button")];
      expect(
        buttons.slice(1).map((b) => b.getAttribute("aria-label") ?? b.textContent?.trim()),
      ).toEqual([
        "tauminus",
        "Search commands",
        expect.stringMatching(/Inspector$/),
        "Minimize",
        "Maximize",
        "Close to tray",
      ]);
      for (const button of buttons) {
        expect(button.closest(`[${DRAG_REGION}]:not(header)`)).toBeNull();
        // A press at its centre lands on the button, even the search button
        // that sits over the spacer, so it clicks rather than drags.
        const box = button.getBoundingClientRect();
        const x = box.left + box.width / 2;
        const y = box.top + box.height / 2;
        expect(button.contains(document.elementFromPoint(x, y))).toBe(true);
        expect(dragsAt(x, y)).toBe(false);
      }

      // The empty space either side of the search button moves the window.
      const search = view.getByRole("button", { name: "Search commands" }).element();
      const menu = view.getByRole("button", { name: "tauminus" }).element();
      const inspector = buttons[3];
      if (!inspector) throw new Error("the title bar has no Inspector button");
      const s = search.getBoundingClientRect();
      const middle = s.top + s.height / 2;
      const leftGap = (menu.getBoundingClientRect().right + s.left) / 2;
      const rightGap = (s.right + inspector.getBoundingClientRect().left) / 2;
      expect(dragsAt(leftGap, middle)).toBe(true);
      expect(dragsAt(rightGap, middle)).toBe(true);
      // So does the header's top edge, above the controls.
      const top = header.getBoundingClientRect().top + 1;
      expect(dragsAt(leftGap, top)).toBe(true);
      // oxlint-disable-next-line no-await-in-loop -- see above
      await view.unmount();
    }
  });

  it("has a header with the toggles and search, a body with the three slots, and a status bar", async () => {
    const { view } = await at(1400, {
      inspector: <aside aria-label="Inspector">files</aside>,
    });
    await expect.element(view.getByRole("banner")).toBeVisible();
    await expect.element(view.getByRole("button", { name: "Collapse sidebar" })).toBeVisible();
    await expect.element(view.getByRole("button", { name: "tauminus" })).toBeVisible();
    await expect.element(view.getByRole("button", { name: "Search commands" })).toBeVisible();
    await expect.element(view.getByRole("button", { name: "Hide Inspector" })).toBeVisible();
    await expect
      .element(view.getByRole("navigation", { name: "Hosts", exact: true }))
      .toBeVisible();
    await expect.element(view.getByText("work")).toBeVisible();
    await expect.element(view.getByRole("complementary", { name: "Inspector" })).toBeVisible();
    await expect
      .element(view.getByRole("contentinfo", { name: "Status bar" }))
      .toHaveTextContent("Local shell");
  });

  it("names the selected host in the status bar", async () => {
    const { view } = await at(1200, {
      status: { kind: "remote", name: "db-prod" },
    });
    await expect
      .element(view.getByRole("contentinfo", { name: "Status bar" }))
      .toHaveTextContent("db-prod");
  });

  it("switches between the tree and the rail from the header, never hiding the sidebar", async () => {
    const changes: SidebarLayout[] = [];
    const { view } = await at(1200, { onSidebarLayoutChange: (next) => changes.push(next) });
    expect(tree()).not.toBeNull();
    expect(rail()).toBeNull();
    await userEvent.click(view.getByRole("button", { name: "Collapse sidebar" }));
    expect(changes).toEqual([{ form: "rail", width: 256 }]);
    expect(tree()).toBeNull();
    expect(rail()).not.toBeNull();
    expect(rail()?.parentElement?.getBoundingClientRect().width).toBe(60);
    const toggle = view.getByRole("button", { name: "Expand sidebar" });
    await expect.element(toggle).toHaveAttribute("aria-expanded", "false");
    await userEvent.click(toggle);
    expect(changes.at(-1)).toEqual({ form: "tree", width: 256 });
    expect(tree()).not.toBeNull();
    expect(rail()).toBeNull();
  });

  it("docks the rail in a narrow window and opens the tree as a sheet over the work area", async () => {
    const { view, mode } = await at(500);
    await vi.waitFor(() => expect(mode()).toBe("narrow"));
    expect(rail()).not.toBeNull();
    expect(tree()).toBeNull();
    // A narrow window has no edge to drag: the rail is all that docks.
    expect(edge()).toBeNull();
    const toggle = view.getByRole("banner").getByRole("button", { name: "Show hosts" });
    // It opens a sheet: screen readers hear collapsed or expanded, not pressed.
    await expect.element(toggle).toHaveAttribute("aria-expanded", "false");
    expect(toggle.element().hasAttribute("aria-pressed")).toBe(false);
    await userEvent.click(toggle);
    await expect.element(view.getByRole("dialog", { name: "Sidebar" })).toBeVisible();
    await expect
      .element(view.getByRole("banner").getByRole("button", { name: "Hide hosts" }))
      .toHaveAttribute("aria-expanded", "true");
    await expect
      .element(view.getByRole("navigation", { name: "Hosts", exact: true }))
      .toBeVisible();
    expect(rail()).not.toBeNull();
    await userEvent.keyboard("{Escape}");
    expect(document.querySelector('[role="dialog"]')).toBeNull();
    expect(rail()).not.toBeNull();
  });

  it("keeps the rail mounted while a workspace dialog is open", async () => {
    const { view } = await at(1200, {
      sidebarLayout: { form: "rail", width: 256 },
      children: <Native />,
    });
    const original = rail();
    expect(original).not.toBeNull();
    await userEvent.click(view.getByRole("button", { name: "Open editor" }));
    await expect.element(view.getByRole("dialog", { name: "Editor" })).toBeVisible();
    expect(rail()).toBe(original);
    expect(tree()).toBeNull();
    await userEvent.keyboard("{Escape}");
    expect(rail()).toBe(original);
  });

  it("resizes the tree by dragging its edge and saves once, on release", async () => {
    const changes: SidebarLayout[] = [];
    await at(1200, { onSidebarLayoutChange: (next) => changes.push(next) });
    expect(edge()?.getAttribute("aria-valuenow")).toBe("256");
    pointer("pointerdown", 256);
    pointer("pointermove", 300);
    await vi.waitFor(() => expect(treeWidth()).toBe(300));
    expect(changes).toEqual([]);
    pointer("pointerup", 300);
    expect(changes).toEqual([{ form: "tree", width: 300 }]);
    await vi.waitFor(() => expect(edge()?.getAttribute("aria-valuenow")).toBe("300"));
  });

  it("switches to the rail below 120 px and back to the tree above 200 px, with nothing between", async () => {
    const changes: SidebarLayout[] = [];
    await at(1200, { onSidebarLayoutChange: (next) => changes.push(next) });
    pointer("pointerdown", 256);
    pointer("pointermove", 130);
    // 130 px is under the tree's narrowest, so the tree stops at 184.
    await vi.waitFor(() => expect(treeWidth()).toBe(184));
    pointer("pointermove", 119);
    await vi.waitFor(() => expect(rail()).not.toBeNull());
    expect(tree()).toBeNull();
    // Between the thresholds the rail stays.
    pointer("pointermove", 150);
    pointer("pointermove", 200);
    expect(rail()).not.toBeNull();
    pointer("pointermove", 201);
    await vi.waitFor(() => expect(tree()).not.toBeNull());
    expect(treeWidth()).toBe(201);
    // Back below 200, the tree holds until 120.
    pointer("pointermove", 150);
    await vi.waitFor(() => expect(treeWidth()).toBe(184));
    expect(rail()).toBeNull();
    pointer("pointermove", 90);
    await vi.waitFor(() => expect(rail()).not.toBeNull());
    pointer("pointerup", 90);
    // The rail keeps the width the drag started from for the way back,
    // not the narrowest tree the drag passed through.
    expect(changes).toEqual([{ form: "rail", width: 256 }]);
  });

  it("drops a drag the narrow window interrupts, and the toggle still works after", async () => {
    const changes: SidebarLayout[] = [];
    const { mode } = await at(1200, { onSidebarLayoutChange: (next) => changes.push(next) });
    const box = document.querySelector<HTMLElement>("[data-frame-mode]")?.parentElement;
    if (!box) throw new Error("no frame box");
    pointer("pointerdown", 256);
    pointer("pointermove", 90);
    await vi.waitFor(() => expect(rail()).not.toBeNull());
    // The edge goes away with no release.
    box.style.width = "500px";
    await vi.waitFor(() => expect(mode()).toBe("narrow"));
    expect(edge()).toBeNull();
    box.style.width = "1200px";
    await vi.waitFor(() => expect(mode()).toBe("wide"));
    // The saved tree shows again; the dropped drag saved nothing.
    await vi.waitFor(() => expect(tree()).not.toBeNull());
    expect(treeWidth()).toBe(256);
    expect(changes).toEqual([]);
    await userEvent.click(
      document.querySelector<HTMLElement>('header [aria-label="Collapse sidebar"]')!,
    );
    expect(changes).toEqual([{ form: "rail", width: 256 }]);
    await vi.waitFor(() => expect(rail()).not.toBeNull());
  });

  it("drops a drag whose pointer capture is lost", async () => {
    const changes: SidebarLayout[] = [];
    await at(1200, { onSidebarLayoutChange: (next) => changes.push(next) });
    pointer("pointerdown", 256);
    pointer("pointermove", 320);
    await vi.waitFor(() => expect(treeWidth()).toBe(320));
    pointer("lostpointercapture", 320);
    await vi.waitFor(() => expect(treeWidth()).toBe(256));
    pointer("pointermove", 360);
    pointer("pointerup", 360);
    expect(treeWidth()).toBe(256);
    expect(changes).toEqual([]);
  });

  it("keeps a drag on its own pointer while a second pointer presses, moves and lets go", async () => {
    const changes: SidebarLayout[] = [];
    await at(1200, { onSidebarLayoutChange: (next) => changes.push(next) });
    pointer("pointerdown", 256, 1);
    pointer("pointermove", 300, 1);
    await vi.waitFor(() => expect(treeWidth()).toBe(300));
    // A second pointer neither takes the drag over nor ends it.
    pointer("pointerdown", 350, 2);
    pointer("pointermove", 380, 2);
    pointer("pointerup", 380, 2);
    pointer("pointercancel", 380, 2);
    pointer("lostpointercapture", 380, 2);
    expect(changes).toEqual([]);
    pointer("pointermove", 320, 1);
    await vi.waitFor(() => expect(treeWidth()).toBe(320));
    pointer("pointerup", 320, 1);
    expect(changes).toEqual([{ form: "tree", width: 320 }]);
  });

  it("puts a drag back on Escape and saves nothing", async () => {
    const changes: SidebarLayout[] = [];
    await at(1200, { onSidebarLayoutChange: (next) => changes.push(next) });
    pointer("pointerdown", 256);
    pointer("pointermove", 90);
    await vi.waitFor(() => expect(rail()).not.toBeNull());
    await userEvent.keyboard("{Escape}");
    await vi.waitFor(() => expect(tree()).not.toBeNull());
    expect(treeWidth()).toBe(256);
    pointer("pointerup", 90);
    expect(changes).toEqual([]);
  });

  it("moves the edge by key: arrows by 16 px, Left at the narrowest to the rail, Right back", async () => {
    const changes: SidebarLayout[] = [];
    await at(1200, {
      sidebarLayout: { form: "tree", width: 200 },
      onSidebarLayoutChange: (next) => changes.push(next),
    });
    const sep = edge();
    expect(sep?.getAttribute("aria-label")).toBe("Resize sidebar");
    expect(sep?.getAttribute("aria-orientation")).toBe("vertical");
    sep?.focus();
    await userEvent.keyboard("{ArrowRight}");
    await userEvent.keyboard("{ArrowLeft}");
    await userEvent.keyboard("{ArrowLeft}");
    await userEvent.keyboard("{ArrowLeft}");
    expect(changes).toEqual([
      { form: "tree", width: 216 },
      { form: "tree", width: 200 },
      { form: "tree", width: 184 },
      { form: "rail", width: 184 },
    ]);
    expect(rail()).not.toBeNull();
    expect(edge()?.getAttribute("aria-valuetext")).toBe("Icon rail");
    edge()?.focus();
    await userEvent.keyboard("{ArrowRight}");
    await userEvent.keyboard("{End}");
    expect(changes.slice(4)).toEqual([
      { form: "tree", width: 184 },
      { form: "tree", width: 420 },
    ]);
    await userEvent.keyboard("{Home}");
    expect(changes.at(-1)).toEqual({ form: "tree", width: 184 });
  });

  it("moves the edge by key from the width it shows, when the window clamps the saved one", async () => {
    const changes: SidebarLayout[] = [];
    // 800 px shows a saved 400 px tree at 280.
    await at(800, {
      sidebarLayout: { form: "tree", width: 400 },
      onSidebarLayoutChange: (next) => changes.push(next),
    });
    await vi.waitFor(() => expect(treeWidth()).toBe(280));
    edge()?.focus();
    await userEvent.keyboard("{ArrowLeft}");
    expect(changes).toEqual([{ form: "tree", width: 264 }]);
    await vi.waitFor(() => expect(treeWidth()).toBe(264));
  });

  it("advertises as its maximum the width End reaches, the tree's widest in a roomy window", async () => {
    const changes: SidebarLayout[] = [];
    // 1280 px leaves 760 px after the work area, more than the tree's 420.
    await at(1280, { onSidebarLayoutChange: (next) => changes.push(next) });
    expect(edge()?.getAttribute("aria-valuemax")).toBe("420");
    edge()?.focus();
    await userEvent.keyboard("{End}");
    expect(changes).toEqual([{ form: "tree", width: 420 }]);
    await vi.waitFor(() => expect(edge()?.getAttribute("aria-valuenow")).toBe("420"));
    expect(edge()?.getAttribute("aria-valuemax")).toBe(edge()?.getAttribute("aria-valuenow"));
  });

  it("clamps a saved width that does not fit to the tree's bounds and the window", async () => {
    const wide = await at(1400, { sidebarLayout: { form: "tree", width: 9000 } });
    await vi.waitFor(() => expect(treeWidth()).toBe(420));
    await wide.view.unmount();
    // 800 px leaves the work area its 520 px with a tree of 280.
    const medium = await at(800, { sidebarLayout: { form: "tree", width: 400 } });
    await vi.waitFor(() => expect(medium.mode()).toBe("medium"));
    await vi.waitFor(() => expect(treeWidth()).toBe(280));
    expect(edge()?.getAttribute("aria-valuemax")).toBe("280");
  });

  it("keeps the Inspector toggle off, with its reason, until an Inspector exists", async () => {
    const { view } = await at(1400, {
      inspectorReason: "The Inspector arrives with M7-03",
    });
    const toggle = view.getByRole("button", { name: "Show Inspector" });
    await expect.element(toggle).toHaveAttribute("aria-disabled", "true");
    await expect.element(toggle).toHaveAttribute("data-reason", "The Inspector arrives with M7-03");
  });

  it("shows the Inspector as a sheet in a medium window", async () => {
    const { view, mode } = await at(SIDEBAR_WIDTH + MAIN_MIN + 10, {
      inspector: <aside aria-label="Inspector files">files</aside>,
    });
    await vi.waitFor(() => expect(mode()).toBe("medium"));
    await userEvent.click(view.getByRole("button", { name: "Show Inspector" }));
    await expect.element(view.getByRole("dialog", { name: "Inspector" })).toBeVisible();
  });

  it("runs the search callback", async () => {
    const onSearch = vi.fn<() => void>();
    const { view } = await at(1200, { onSearch });
    await userEvent.click(view.getByRole("button", { name: "Search commands" }));
    expect(onSearch).toHaveBeenCalledOnce();
  });
});

function Native() {
  const ref = useRef<HTMLDialogElement>(null);
  return (
    <>
      <button type="button" onClick={() => ref.current?.showModal()}>
        Open editor
      </button>
      <dialog ref={ref} aria-label="Editor">
        <input aria-label="Name" />
      </dialog>
    </>
  );
}

describe("Frame sheets", () => {
  it("leaves the sidebar sheet open when Escape closes a native dialog inside it", async () => {
    const { view, mode } = await at(500, { sidebar: <Native /> });
    await vi.waitFor(() => expect(mode()).toBe("narrow"));
    await userEvent.click(view.getByRole("button", { name: "Show hosts" }));
    await userEvent.click(view.getByRole("button", { name: "Open editor" }));
    await expect.element(view.getByRole("dialog", { name: "Editor" })).toBeVisible();
    await userEvent.keyboard("{Escape}");
    await expect.element(view.getByRole("dialog", { name: "Sidebar" })).toBeVisible();
    await userEvent.keyboard("{Escape}");
    expect(document.querySelector('[aria-label="Sidebar"]')).toBeNull();
  });
});

describe("Frame Inspector sheet", () => {
  it("stays closed when the window grows to wide and shrinks again", async () => {
    const inspector = <aside aria-label="Inspector files">files</aside>;
    const box = (width: number) => (
      <div style={{ width, height: 600 }}>
        <Harness inspector={inspector} />
      </div>
    );
    setTheme("light");
    const view = await render(box(900));
    await vi.waitFor(() => expect(currentMode()).toBe("medium"));
    await userEvent.click(view.getByRole("button", { name: "Show Inspector" }));
    await expect.element(view.getByRole("dialog", { name: "Inspector" })).toBeVisible();

    await view.rerender(box(1200));
    await vi.waitFor(() => expect(currentMode()).toBe("wide"));
    expect(document.querySelector('[role="dialog"]')).toBeNull();

    await view.rerender(box(900));
    await vi.waitFor(() => expect(currentMode()).toBe("medium"));
    expect(document.querySelector('[role="dialog"]')).toBeNull();
  });
});

const inspectorEdge = () => document.querySelector<HTMLElement>("hr.tm-inspector-edge");
/** The docked Inspector's width: the width of the slot that holds it. */
const inspectorWidthNow = () =>
  document
    .querySelector('aside[aria-label="Inspector files"]')
    ?.parentElement?.parentElement?.getBoundingClientRect().width;
const files = <aside aria-label="Inspector files">files</aside>;

/** Sends a pointer event to the Inspector's edge, `width` px from the body's right. */
function inspectorPointer(type: string, width: number) {
  const el = inspectorEdge();
  if (!el) throw new Error("no Inspector edge");
  const right = el.parentElement?.getBoundingClientRect().right ?? 0;
  el.dispatchEvent(
    new PointerEvent(type, {
      bubbles: true,
      cancelable: true,
      pointerId: 1,
      pointerType: "mouse",
      button: 0,
      buttons: type === "pointerup" ? 0 : 1,
      clientX: right - width,
      clientY: 100,
    }),
  );
}

describe("Frame Inspector edge", () => {
  it("docks the Inspector at its saved width and resizes it by its left edge, saving once, on release", async () => {
    const changes: number[] = [];
    await at(1400, {
      inspector: files,
      inspectorWidth: 300,
      onInspectorWidthChange: (next) => changes.push(next),
    });
    await vi.waitFor(() => expect(inspectorWidthNow()).toBe(300));
    expect(inspectorEdge()?.getAttribute("aria-valuenow")).toBe("300");
    inspectorPointer("pointerdown", 300);
    inspectorPointer("pointermove", 400);
    await vi.waitFor(() => expect(inspectorWidthNow()).toBe(400));
    expect(changes).toEqual([]);
    inspectorPointer("pointerup", 400);
    expect(changes).toEqual([400]);
    // The tree keeps its width; the work area gave the room.
    expect(treeWidth()).toBe(256);
  });

  it("puts a drag back on Escape and saves nothing", async () => {
    const changes: number[] = [];
    await at(1400, { inspector: files, onInspectorWidthChange: (next) => changes.push(next) });
    inspectorPointer("pointerdown", 320);
    inspectorPointer("pointermove", 420);
    await vi.waitFor(() => expect(inspectorWidthNow()).toBe(420));
    await userEvent.keyboard("{Escape}");
    await vi.waitFor(() => expect(inspectorWidthNow()).toBe(248));
    inspectorPointer("pointerup", 420);
    expect(changes).toEqual([]);
  });

  it("moves its edge by key, 16 px per arrow the way the arrow points, and announces the width", async () => {
    const changes: number[] = [];
    await at(1400, { inspector: files, onInspectorWidthChange: (next) => changes.push(next) });
    const sep = inspectorEdge();
    expect(sep?.getAttribute("aria-label")).toBe("Resize Inspector");
    expect(sep?.getAttribute("aria-orientation")).toBe("vertical");
    expect(sep?.getAttribute("aria-valuemin")).toBe("200");
    sep?.focus();
    await userEvent.keyboard("{ArrowLeft}");
    await vi.waitFor(() => expect(inspectorEdge()?.getAttribute("aria-valuetext")).toBe("264 px"));
    expect(inspectorEdge()?.getAttribute("aria-valuenow")).toBe("264");
    await userEvent.keyboard("{ArrowRight}");
    await userEvent.keyboard("{ArrowRight}");
    await userEvent.keyboard("{Home}");
    await userEvent.keyboard("{End}");
    expect(changes).toEqual([264, 248, 232, 200, 460]);
    await vi.waitFor(() => expect(inspectorWidthNow()).toBe(460));
    expect(inspectorEdge()?.getAttribute("aria-valuemax")).toBe("460");
  });

  it("keeps each panel's width in px when the window resizes", async () => {
    const { view } = await at(1400, { inspector: files, inspectorWidth: 360 });
    await vi.waitFor(() => expect(inspectorWidthNow()).toBe(360));
    for (const width of [1700, 1200]) {
      // oxlint-disable-next-line no-await-in-loop -- one window size after the other
      await view.rerender(
        <div style={{ width, height: 600 }}>
          <Harness inspector={files} inspectorWidth={360} />
        </div>,
      );
      // oxlint-disable-next-line no-await-in-loop -- see above
      await vi.waitFor(() =>
        expect(edge()?.parentElement?.getBoundingClientRect().width).toBe(width),
      );
      expect(inspectorWidthNow()).toBe(360);
      expect(treeWidth()).toBe(256);
    }
  });

  it("clamps a saved width to 200 to 460 px, and narrows the tree before the Inspector in a tight window", async () => {
    const wide = await at(1600, { inspector: files, inspectorWidth: 9000 });
    await vi.waitFor(() => expect(inspectorWidthNow()).toBe(460));
    await wide.view.unmount();
    const narrow = await at(1600, { inspector: files, inspectorWidth: 10 });
    await vi.waitFor(() => expect(inspectorWidthNow()).toBe(200));
    await narrow.view.unmount();
    // 1150 px, wide: the work area keeps 520, the tree goes to its narrowest
    // 184, and the Inspector shows 446 of its 460.
    const tight = await at(1150, { inspector: files, inspectorWidth: 460 });
    await vi.waitFor(() => expect(tight.mode()).toBe("wide"));
    await vi.waitFor(() => expect(inspectorWidthNow()).toBe(446));
    expect(treeWidth()).toBe(184);
    expect(inspectorEdge()?.getAttribute("aria-valuemax")).toBe("446");
  });
});
