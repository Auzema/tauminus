// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ReactNode } from "react";
import { afterEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { IconButton } from "./Button.tsx";
import { Dialog } from "./Dialog.tsx";
import { More } from "./icons.tsx";
import { Menu, type MenuEntry, useMenu } from "./Menu.tsx";
import { TooltipLayer } from "./Tooltip.tsx";
import { across, html, resetTheme, setTheme, THEMES } from "./test-support.tsx";

afterEach(resetTheme);

function Row({ log }: { log: string[] }) {
  const menu = useMenu();
  const items: MenuEntry[] = [
    { label: "Add project", run: () => log.push("add") },
    { label: "New terminal", reason: "dev-box is disconnected" },
    "sep",
    { label: "Rename", run: () => log.push("rename") },
    { label: "Delete", danger: true, run: () => log.push("delete") },
  ];
  return (
    <>
      <div
        role="treeitem"
        tabIndex={0}
        aria-selected="false"
        data-testid="row"
        style={{ width: 200, height: 28 }}
        {...menu.triggerProps}
      >
        dev-box
        <IconButton label="More actions" icon={<More />} {...menu.buttonProps} />
      </div>
      {menu.at ? (
        <Menu
          x={menu.at.x}
          y={menu.at.y}
          label="dev-box actions"
          items={items}
          onClose={menu.close}
          opener={menu.at.opener}
        />
      ) : null}
    </>
  );
}

const menu = () => document.body.querySelector<HTMLElement>('[role="menu"]');
const focused = () =>
  document.activeElement?.textContent?.replace(/dev-box is disconnected/, "").trim();

/** Waits out the opening animation, which moves and scales the box. */
const settled = async (el: Element | null | undefined) => {
  await Promise.all((el?.getAnimations() ?? []).map((a) => a.finished));
};

describe("Menu", () => {
  it("fits desktop actions to their labels and keeps full reasons outside the row", async () => {
    const screen = await render(
      <Custom
        items={[
          { label: "Close", kbd: "Ctrl+Shift+W", run: vi.fn<() => void>() },
          { label: "Locate opened file", reason: "Open a project file before locating it" },
        ]}
      />,
    );
    await screen.getByRole("button", { name: "Actions" }).click();
    await settled(menu());
    const box = screen.getByRole("menu").element();
    const close = screen.getByRole("menuitem", { name: "Close" }).element();
    expect(box.clientWidth).toBe(212);
    expect(close.getBoundingClientRect().left - box.getBoundingClientRect().left).toBe(4);
    expect(close.clientHeight).toBe(26);
    expect(getComputedStyle(close.querySelector("kbd")!).backgroundColor).toBe("rgba(0, 0, 0, 0)");
    const locate = screen.getByRole("menuitem", { name: "Locate opened file" });
    await expect
      .element(locate)
      .toHaveAccessibleDescription("Open a project file before locating it");
    expect(locate.element().clientHeight).toBe(close.clientHeight);
    expect(locate.element().scrollWidth).toBeLessThanOrEqual(locate.element().clientWidth);
  });

  it("opens at the pointer on right-click", async () => {
    const screen = await render(<Row log={[]} />);
    const row = screen.getByTestId("row").element();
    row.dispatchEvent(
      new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 120, clientY: 90 }),
    );
    await expect.poll(menu).not.toBeNull();
    await settled(menu());
    const r = menu()?.getBoundingClientRect();
    expect(Math.abs((r?.left ?? 0) - 120)).toBeLessThan(1);
    expect(Math.abs((r?.top ?? 0) - 90)).toBeLessThan(1);
  });

  it("opens under the row from Shift+F10", async () => {
    const screen = await render(<Row log={[]} />);
    const row = screen.getByTestId("row").element();
    row.focus();
    await userEvent.keyboard("{Shift>}{F10}{/Shift}");
    await expect.poll(menu).not.toBeNull();
    await settled(menu());
    const rowBox = row.getBoundingClientRect();
    const box = menu()?.getBoundingClientRect();
    expect(Math.abs((box?.top ?? 0) - (rowBox.bottom + 2))).toBeLessThan(1);
  });

  it("opens under the row from the Menu key", async () => {
    const screen = await render(<Row log={[]} />);
    screen.getByTestId("row").element().focus();
    await userEvent.keyboard("{ContextMenu}");
    await expect.poll(menu).not.toBeNull();
  });

  it("opens from a button and returns focus to it on Escape", async () => {
    const screen = await render(<Row log={[]} />);
    const button = screen.getByRole("button", { name: "More actions" });
    await button.click();
    await expect.poll(menu).not.toBeNull();
    await userEvent.keyboard("{Escape}");
    expect(menu()).toBeNull();
    expect(document.activeElement).toBe(button.element());
  });

  it("wraps with the arrow keys, visits the unavailable item and jumps with Home and End", async () => {
    const screen = await render(<Row log={[]} />);
    screen.getByTestId("row").element().focus();
    await userEvent.keyboard("{ContextMenu}");
    await expect.poll(menu).not.toBeNull();
    expect(focused()).toBe("Add project");
    await userEvent.keyboard("{ArrowDown}");
    expect(focused()).toBe("New terminal");
    await userEvent.keyboard("{ArrowDown}");
    expect(focused()).toBe("Rename");
    await userEvent.keyboard("{ArrowDown}{ArrowDown}");
    expect(focused()).toBe("Add project");
    await userEvent.keyboard("{ArrowUp}");
    expect(focused()).toBe("Delete");
    await userEvent.keyboard("{Home}");
    expect(focused()).toBe("Add project");
    await userEvent.keyboard("{End}");
    expect(focused()).toBe("Delete");
  });

  it("offers a set of choices as radio items, the current one checked with a mark", async () => {
    const log: string[] = [];
    const items: MenuEntry[] = [
      { label: "Single", checked: true, run: () => log.push("single") },
      { label: "Grid", checked: false, reason: "Needs 3 or more panes" },
      { label: "Stacked", checked: false, run: () => log.push("rows") },
      "sep",
      { label: "Equalize Sizes", run: () => log.push("even") },
    ];
    const screen = await render(
      <Menu x={10} y={10} label="Pane layout" items={items} onClose={() => {}} />,
    );
    const radios = screen.getByRole("menuitemradio").elements();
    expect(radios.map((r) => [r.textContent, r.getAttribute("aria-checked")])).toEqual([
      ["Single", "true"],
      ["GridNeeds 3 or more panes", "false"],
      ["Stacked", "false"],
    ]);
    expect(radios[0]!.querySelector("svg")).not.toBeNull();
    expect(radios[2]!.querySelector("svg")).toBeNull();
    // The arrows move over radio and plain items alike, including the disabled choice.
    await expect.poll(() => document.activeElement?.textContent).toBe("Single");
    await userEvent.keyboard("{ArrowDown}");
    expect(document.activeElement).toBe(radios[1]);
    await userEvent.keyboard("{Enter}{ArrowDown}");
    expect(document.activeElement?.textContent).toBe("Stacked");
    await userEvent.keyboard("{ArrowDown}{Enter}");
    expect(log).toEqual(["even"]);
  });

  it("shows a disabled item's reason and does not run it", async () => {
    const log: string[] = [];
    const screen = await render(<Row log={log} />);
    screen.getByTestId("row").element().focus();
    await userEvent.keyboard("{ContextMenu}");
    await expect.poll(menu).not.toBeNull();
    const off = screen.getByRole("menuitem", { name: "New terminal", exact: true });
    await expect.element(off).toHaveAttribute("aria-disabled", "true");
    expect(off.element().textContent).toContain("dev-box is disconnected");
    html(off.element()).click();
    expect(log).toEqual([]);
    expect(menu()).not.toBeNull();
  });

  it("runs an item, closes, and focus is back on the row first", async () => {
    const log: string[] = [];
    const screen = await render(<Row log={log} />);
    const row = screen.getByTestId("row").element();
    row.focus();
    await userEvent.keyboard("{ContextMenu}{ArrowDown}{ArrowDown}{Enter}");
    expect(log).toEqual(["rename"]);
    expect(menu()).toBeNull();
    expect(document.activeElement).toBe(row);
  });

  it("scrolls long menus below a top trigger without covering it", async () => {
    const items = Array.from({ length: 80 }, (_, i) => ({
      label: `Item ${i}`,
      run: vi.fn<() => void>(),
    }));
    const screen = await render(<Custom items={items} />);
    const trigger = screen.getByRole("button", { name: "Actions" });
    await trigger.click();
    const box = screen.getByRole("menu").element();
    await settled(box);
    const bounds = box.getBoundingClientRect();
    expect(bounds.top).toBeGreaterThanOrEqual(trigger.element().getBoundingClientRect().bottom);
    expect(bounds.bottom).toBeLessThanOrEqual(window.innerHeight - 8);
    expect(box.scrollHeight).toBeGreaterThan(box.clientHeight);
    await userEvent.keyboard("{End}");
    await expect.element(screen.getByRole("menuitem", { name: "Item 79" })).toHaveFocus();
  });

  it("stays 8 px inside the window", async () => {
    const screen = await render(<Row log={[]} />);
    screen
      .getByTestId("row")
      .element()
      .dispatchEvent(
        new MouseEvent("contextmenu", {
          bubbles: true,
          cancelable: true,
          clientX: window.innerWidth + 500,
          clientY: window.innerHeight + 500,
        }),
      );
    await expect.poll(menu).not.toBeNull();
    await Promise.all((menu()?.getAnimations() ?? []).map((a) => a.finished));
    const r = menu()?.getBoundingClientRect();
    expect(Math.round(r?.right ?? 0)).toBeLessThanOrEqual(window.innerWidth - 8);
    expect(Math.round(r?.bottom ?? 0)).toBeLessThanOrEqual(window.innerHeight - 8);
    expect(Math.round(r?.left ?? 0)).toBeGreaterThanOrEqual(8);
  });

  it("stays 8 px inside the window when its width is a fraction of a pixel", async () => {
    // offsetWidth rounds, so a box 233.4 px wide used to end 0.4 px past the margin.
    // Text widths are fractional on some platforms; here the width is set outright.
    const style = document.createElement("style");
    style.textContent = ".tm-menu { width: 233.4px; }";
    document.head.append(style);
    onTestFinished(() => style.remove());
    const screen = await render(<Row log={[]} />);
    screen
      .getByTestId("row")
      .element()
      .dispatchEvent(
        new MouseEvent("contextmenu", {
          bubbles: true,
          cancelable: true,
          clientX: window.innerWidth + 500,
          clientY: window.innerHeight + 500,
        }),
      );
    await expect.poll(menu).not.toBeNull();
    await Promise.all((menu()?.getAnimations() ?? []).map((a) => a.finished));
    const r = menu()?.getBoundingClientRect();
    expect(r?.width).toBeCloseTo(233.4, 1);
    expect(r?.right ?? 0).toBeLessThanOrEqual(window.innerWidth - 8);
  });

  it("works inside a Dialog without losing the Dialog's opener", async () => {
    const screen = await render(
      <Dialog title="Host" onClose={() => undefined}>
        <Row log={[]} />
      </Dialog>,
    );
    const row = screen.getByTestId("row").element();
    row.focus();
    await userEvent.keyboard("{ContextMenu}");
    await expect.poll(menu).not.toBeNull();
    expect(document.body.querySelector('[role="dialog"]')).not.toBeNull();
    await userEvent.keyboard("{Escape}");
    expect(menu()).toBeNull();
    expect(document.body.querySelector('[role="dialog"]')).not.toBeNull();
  });
});

describe("Menu in both themes", () => {
  for (const theme of THEMES) {
    it(`mounts with the ${theme} class`, async () => {
      setTheme(theme);
      const screen = await render(<Row log={[]} />);
      screen.getByTestId("row").element().focus();
      await userEvent.keyboard("{ContextMenu}");
      await expect.poll(menu).not.toBeNull();
      expect(menu()?.getAttribute("role")).toBe("menu");
      expect(getComputedStyle(html(menu())).backgroundColor).not.toBe("rgba(0, 0, 0, 0)");
      const painted = across(() => getComputedStyle(html(menu())).backgroundColor);
      expect(painted.light).not.toBe(painted.dark);
    });
  }
});

function Custom({
  items,
  head,
  focusDisabled,
}: {
  items: MenuEntry[];
  head?: ReactNode;
  focusDisabled?: boolean;
}) {
  const m = useMenu();
  return (
    <>
      <button type="button" data-testid="anchor" {...m.buttonProps}>
        Actions
      </button>
      <button type="button">After</button>
      {m.at ? (
        <Menu
          x={m.at.x}
          y={m.at.y}
          label="Actions"
          items={items}
          onClose={m.close}
          opener={m.at.opener}
          head={head}
          {...(focusDisabled === undefined ? {} : { focusDisabled })}
        />
      ) : null}
    </>
  );
}

const agentLauncher = (agent: MenuEntry) => (
  <>
    <TooltipLayer />
    <Custom items={[{ label: "Shell", run: () => {} }, agent]} />
  </>
);

describe("Menu keyboard and reasons", () => {
  it("explains a compact action that becomes unavailable without losing focus", async () => {
    const ready = agentLauncher({ label: "Agent", run: () => {} });
    const unavailable = agentLauncher({ label: "Agent", reason: "Host offline" });
    const view = await render(ready);
    await view.getByRole("button", { name: "Actions" }).click();
    await settled(menu());
    await userEvent.keyboard("{ArrowDown}");
    const agent = view.getByRole("menuitem", { name: "Agent" });
    const tip = view.getByRole("tooltip");
    await expect.element(agent).toHaveFocus();
    await expect.element(tip).not.toBeInTheDocument();
    await view.rerender(unavailable);
    await expect.element(tip).toHaveTextContent("Agent. Host offline");
    await view.rerender(ready);
    await expect.element(tip).not.toBeInTheDocument();
    await view.rerender(unavailable);
    await expect.element(tip).toHaveTextContent("Agent. Host offline");
    await expect.element(agent).toHaveFocus();
  });

  it("updates a hovered reason as inventory changes and dismisses it when available", async () => {
    const view = await render(agentLauncher({ label: "Agent", reason: "Checking inventory" }));
    await view.getByRole("button", { name: "Actions" }).click();
    await settled(menu());
    await userEvent.hover(view.getByRole("menuitem", { name: "Agent" }));
    const tip = view.getByRole("tooltip");
    await expect.element(tip).toHaveTextContent("Agent. Checking inventory");
    await view.rerender(agentLauncher({ label: "Agent", reason: "Missing executable" }));
    await expect.element(tip).toHaveTextContent("Agent. Missing executable");
    await view.rerender(agentLauncher({ label: "Agent", run: () => {} }));
    await expect.element(tip).not.toBeInTheDocument();
  });

  it("explains compact actions on focus and closes the tooltip and menu together on Escape", async () => {
    const screen = await render(
      <>
        <TooltipLayer />
        <Custom
          items={[
            { label: "Copy", run: () => {} },
            { label: "Paste", reason: "The clipboard is empty", kbd: "Ctrl+V" },
          ]}
        />
      </>,
    );
    await screen.getByRole("button", { name: "Actions" }).click();
    const box = screen.getByRole("menu").element();
    await settled(box);
    box.style.maxHeight = "36px";
    const scrolled = new Promise((resolve) =>
      box.addEventListener("scroll", resolve, { once: true }),
    );
    await userEvent.keyboard("{ArrowDown}");
    await scrolled;
    const paste = screen.getByRole("menuitem", { name: "Paste" });
    await expect.element(paste).toHaveAccessibleDescription("The clipboard is empty Ctrl+V");
    expect(paste.element().clientHeight).toBe(26);
    expect(paste.element().querySelector("kbd")?.textContent).toBe("Ctrl+V");
    const tip = screen.getByRole("tooltip");
    await expect.element(tip).toHaveTextContent("Paste. The clipboard is empty");
    await userEvent.keyboard("{Escape}");
    await expect.element(tip).not.toBeInTheDocument();
    await expect.element(screen.getByRole("button", { name: "Actions" })).toHaveFocus();
    expect(menu()).toBeNull();
  });

  it("returns from a submenu to the right trigger before dismissing the menu", async () => {
    const screen = await render(
      <Custom
        items={[
          { label: "One", run: () => undefined },
          { label: "Session", submenu: [{ label: "Record", reason: "Offline" }] },
        ]}
      />,
    );
    const opener = screen.getByTestId("anchor");
    opener.element().focus();
    await userEvent.keyboard("{Enter}{End}");
    const session = screen.getByRole("menuitem", { name: "Session" });
    await expect.element(session).toHaveAttribute("aria-haspopup", "menu");
    await userEvent.keyboard("{ArrowRight}");
    await expect.element(screen.getByRole("menuitem", { name: "Back" })).toHaveFocus();
    await expect
      .element(screen.getByRole("menuitem", { name: "Record" }))
      .toHaveAccessibleDescription("Offline");
    await userEvent.keyboard("{Escape}");
    await expect.element(session).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await screen.getByRole("menuitem", { name: "Back" }).click();
    await expect.element(session).toHaveFocus();
    await userEvent.keyboard("{Escape}");
    await expect.element(opener).toHaveFocus();
  });

  it("closes on Tab and puts focus back on the opener, so Tab moves on from it", async () => {
    const screen = await render(<Custom items={[{ label: "One", run: () => undefined }]} />);
    const anchor = screen.getByRole("button", { name: "Actions" });
    await anchor.click();
    await expect.poll(menu).not.toBeNull();
    await userEvent.keyboard("{Tab}");
    expect(menu()).toBeNull();
    expect(document.activeElement?.textContent).toBe("After");
  });

  it("takes focus itself when every item is unavailable, and Escape closes it", async () => {
    const screen = await render(
      <Custom
        items={[
          { label: "One", reason: "No host" },
          { label: "Two", reason: "No host" },
        ]}
      />,
    );
    const anchor = screen.getByRole("button", { name: "Actions" });
    await anchor.click();
    await expect.poll(menu).not.toBeNull();
    expect(document.activeElement).toBe(menu());
    await userEvent.keyboard("{ArrowDown}");
    await expect.element(screen.getByRole("menuitem", { name: "One" })).toHaveFocus();
    await userEvent.keyboard("{Escape}");
    expect(menu()).toBeNull();
    expect(document.activeElement).toBe(anchor.element());
  });

  it("keeps a shortcut distinct from a text hint and announces both with the reason", async () => {
    const screen = await render(
      <Custom
        items={[{ label: "Paste", hint: "Terminal", kbd: "Ctrl+V", reason: "Clipboard is empty" }]}
      />,
    );
    await screen.getByRole("button", { name: "Actions" }).click();
    const item = screen.getByRole("menuitem", { name: "Paste", exact: true });
    await expect.element(item).toHaveAccessibleDescription("Clipboard is empty Terminal Ctrl+V");
    expect(item.element().querySelector("kbd")?.textContent).toBe("Ctrl+V");
    expect(item.element().querySelectorAll("small")).toHaveLength(1);
  });

  it("shows the reason and shortcut when a menu opens from the keyboard", async () => {
    const screen = await render(
      <Custom items={[{ label: "Paste", hint: "Ctrl+V", reason: "Clipboard is empty" }]} />,
    );
    screen.getByRole("button", { name: "Actions" }).element().focus();
    await userEvent.keyboard("{Enter}");
    await expect.poll(menu).not.toBeNull();
    const item = screen.getByRole("menuitem", { name: "Paste", exact: true }).element();
    const notes = [...item.querySelectorAll("small")];
    expect(notes.map((note) => note.textContent)).toEqual(["Ctrl+V"]);
    for (const note of notes) {
      expect(note.getBoundingClientRect().height).toBeGreaterThan(10);
      expect(note.scrollWidth).toBeLessThanOrEqual(note.clientWidth + 1);
    }
    expect(item.getAttribute("aria-disabled")).toBe("true");
    await expect
      .element(screen.getByRole("menuitem", { name: "Paste", exact: true }))
      .toHaveAccessibleDescription("Clipboard is empty Ctrl+V");
  });

  it("toggles from its own opener instead of closing and reopening", async () => {
    const screen = await render(<Custom items={[{ label: "One", run: () => undefined }]} />);
    const anchor = screen.getByRole("button", { name: "Actions" });
    await anchor.click();
    await expect.poll(menu).not.toBeNull();
    await anchor.click();
    await expect.poll(menu).toBeNull();
    await anchor.click();
    await expect.poll(menu).not.toBeNull();
  });

  it("accepts two items with the same label without a duplicate key warning", async () => {
    const error = vi.spyOn(console, "error").mockImplementation(() => undefined);
    const screen = await render(
      <Custom
        items={[
          { label: "Open", run: () => undefined },
          "sep",
          { label: "Open", run: () => undefined },
          "sep",
        ]}
      />,
    );
    await screen.getByRole("button", { name: "Actions" }).click();
    await expect.poll(menu).not.toBeNull();
    expect(screen.getByRole("menuitem", { name: "Open" }).all()).toHaveLength(2);
    expect(error.mock.calls.flat().join(" ")).not.toContain("same key");
    error.mockRestore();
  });

  it("ignores Escape while an input method is composing", async () => {
    const screen = await render(<Custom items={[{ label: "One", run: () => undefined }]} />);
    await screen.getByRole("button", { name: "Actions" }).click();
    await expect.poll(menu).not.toBeNull();
    document.activeElement?.dispatchEvent(
      new KeyboardEvent("keydown", {
        key: "Escape",
        isComposing: true,
        bubbles: true,
        cancelable: true,
      }),
    );
    expect(menu()).not.toBeNull();
  });

  it("keeps Tab inside a Dialog: it closes the menu and moves on from the opener", async () => {
    const screen = await render(
      <Dialog title="Host" onClose={() => undefined}>
        <Custom items={[{ label: "One", run: () => undefined }]} />
      </Dialog>,
    );
    await screen.getByRole("button", { name: "Actions" }).click();
    await expect.poll(menu).not.toBeNull();
    await userEvent.keyboard("{Tab}");
    expect(menu()).toBeNull();
    expect(document.activeElement?.textContent).toBe("After");
    expect(screen.getByRole("dialog").element().contains(document.activeElement)).toBe(true);
  });
});

function Probe() {
  const m = useMenu();
  return (
    <>
      <div role="treeitem" aria-selected="false" tabIndex={0} data-testid="row" {...m.triggerProps}>
        dev-box
      </div>
      <button type="button" {...m.buttonProps}>
        More
      </button>
      {m.at ? (
        <Menu
          x={m.at.x}
          y={m.at.y}
          label="Row"
          items={[{ label: "New terminal", reason: "dev-box is disconnected" }]}
          onClose={m.close}
          opener={m.at.opener}
        />
      ) : null}
    </>
  );
}

describe("Menu opener semantics", () => {
  it("announces a menu behind the trigger, and names a disabled item without its reason", async () => {
    const screen = await render(<Probe />);
    expect(screen.getByTestId("row").element().getAttribute("aria-haspopup")).toBe("menu");
    expect(screen.getByTestId("row").element().hasAttribute("aria-expanded")).toBe(false);
    const more = screen.getByRole("button", { name: "More" });
    await expect.element(more).toHaveAttribute("aria-haspopup", "menu");
    await expect.element(more).toHaveAttribute("aria-expanded", "false");
    await more.click();
    await expect.element(more).toHaveAttribute("aria-expanded", "true");
    const item = screen.getByRole("menuitem", { name: "New terminal", exact: true });
    const description = document.getElementById(
      item.element().getAttribute("aria-describedby") ?? "",
    );
    expect(description?.textContent).toBe("dev-box is disconnected");
    expect(item.element().getAttribute("aria-labelledby")).not.toBe(
      item.element().getAttribute("aria-describedby"),
    );
  });
});

/** An item's name, without the reason or hint beside it. */
const nameOf = (el: Element | null | undefined) =>
  el && document.getElementById(el.getAttribute("aria-labelledby") ?? "")?.textContent;
const focusedName = () => nameOf(document.activeElement);
/** Opens a menu of `items` from its button and returns it. */
async function openCustom(
  items: MenuEntry[],
  extra: { head?: ReactNode; focusDisabled?: boolean } = {},
): Promise<HTMLElement> {
  const screen = await render(
    <Custom
      items={items}
      head={extra.head}
      {...(extra.focusDisabled === undefined ? {} : { focusDisabled: extra.focusDisabled })}
    />,
  );
  await screen.getByTestId("anchor").click();
  await expect.poll(menu).not.toBeNull();
  return menu()!;
}

describe("Menu groups and head", () => {
  it("groups the items after a heading under its name, up to the next heading or separator", async () => {
    const log: string[] = [];
    const box = await openCustom([
      { heading: "Terminal" },
      { label: "bash", run: () => log.push("bash") },
      { label: "zsh", run: () => log.push("zsh") },
      { heading: "Settings" },
      { label: "Host settings", run: () => log.push("settings") },
      "sep",
      { label: "Close", run: () => log.push("close") },
    ]);
    const groups = Array.from(box.querySelectorAll('[role="group"]'));
    expect(groups.map(nameOf)).toEqual(["Terminal", "Settings"]);
    expect(
      groups.map((g) => Array.from(g.querySelectorAll('[role="menuitem"]')).map(nameOf)),
    ).toEqual([["bash", "zsh"], ["Host settings"]]);
    const close = Array.from(box.querySelectorAll('[role="menuitem"]')).find(
      (el) => nameOf(el) === "Close",
    );
    expect(close?.closest('[role="group"]')).toBeNull();
    // Headings are not items: the arrows pass over them.
    expect(box.querySelectorAll('[role="menuitem"]')).toHaveLength(4);
    await expect.poll(focusedName).toBe("bash");
    await userEvent.keyboard("{ArrowDown}{ArrowDown}");
    expect(focusedName()).toBe("Host settings");
    await userEvent.keyboard("{ArrowDown}{Enter}");
    expect(log).toEqual(["close"]);
  });

  it("describes the menu with its head, which is not an item", async () => {
    const box = await openCustom([{ label: "bash", run: () => {} }], {
      head: (
        <>
          <strong>web</strong>
          <span>/srv/api</span>
        </>
      ),
    });
    const head = document.getElementById(box.getAttribute("aria-describedby") ?? "");
    expect(head?.textContent).toBe("web/srv/api");
    expect(head?.closest('[role="menuitem"]')).toBeNull();
    expect(box.querySelectorAll('[role="menuitem"]')).toHaveLength(1);
  });

  it("has no description without a head", async () => {
    const box = await openCustom([{ label: "bash", run: () => {} }]);
    expect(box.hasAttribute("aria-describedby")).toBe(false);
  });

  it("stops on unavailable items with focusDisabled, starting on the first item", async () => {
    await openCustom(
      [
        { label: "Agent", reason: "no agents yet" },
        { label: "bash", run: () => {} },
        { label: "Preview", reason: "no preview yet" },
      ],
      { focusDisabled: true },
    );
    await expect.poll(focusedName).toBe("Agent");
    await userEvent.keyboard("{ArrowDown}");
    expect(focusedName()).toBe("bash");
    await userEvent.keyboard("{ArrowDown}");
    expect(focusedName()).toBe("Preview");
    expect(document.activeElement?.getAttribute("aria-disabled")).toBe("true");
    await userEvent.keyboard("{ArrowDown}");
    expect(focusedName()).toBe("Agent");
    await userEvent.keyboard("{End}");
    expect(focusedName()).toBe("Preview");
    await userEvent.keyboard("{Home}");
    expect(focusedName()).toBe("Agent");
    // Enter on it runs nothing and keeps the menu open.
    await userEvent.keyboard("{Enter}");
    expect(menu()).not.toBeNull();
  });

  it("with focusDisabled and no available item, focuses the first one and Escape still closes", async () => {
    await openCustom(
      [
        { label: "Agent", reason: "no agents yet" },
        { label: "Preview", reason: "no preview yet" },
      ],
      { focusDisabled: true },
    );
    await expect.poll(focusedName).toBe("Agent");
    await userEvent.keyboard("{ArrowUp}");
    expect(focusedName()).toBe("Preview");
    await userEvent.keyboard("{Escape}");
    await expect.poll(menu).toBeNull();
  });
});
