// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, onTestFinished, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { IconButton } from "./Button.tsx";
import { Dialog } from "./Dialog.tsx";
import { More } from "./icons.tsx";
import { Menu, type MenuEntry, useMenu } from "./Menu.tsx";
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

describe("Menu", () => {
  it("opens at the pointer on right-click", async () => {
    const screen = await render(<Row log={[]} />);
    const row = screen.getByTestId("row").element();
    row.dispatchEvent(
      new MouseEvent("contextmenu", { bubbles: true, cancelable: true, clientX: 120, clientY: 90 }),
    );
    await expect.poll(menu).not.toBeNull();
    const r = menu()?.getBoundingClientRect();
    // The opening animation moves the box a few px, so allow for it.
    expect(Math.abs((r?.left ?? 0) - 120)).toBeLessThan(5);
    expect(Math.abs((r?.top ?? 0) - 90)).toBeLessThan(5);
  });

  it("opens under the row from Shift+F10", async () => {
    const screen = await render(<Row log={[]} />);
    const row = screen.getByTestId("row").element();
    row.focus();
    await userEvent.keyboard("{Shift>}{F10}{/Shift}");
    await expect.poll(menu).not.toBeNull();
    const rowBox = row.getBoundingClientRect();
    const box = menu()?.getBoundingClientRect();
    expect(Math.abs((box?.top ?? 0) - (rowBox.bottom + 2))).toBeLessThan(5);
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

  it("wraps with the arrow keys, skips the unavailable item and jumps with Home and End", async () => {
    const screen = await render(<Row log={[]} />);
    screen.getByTestId("row").element().focus();
    await userEvent.keyboard("{ContextMenu}");
    await expect.poll(menu).not.toBeNull();
    expect(focused()).toBe("Add project");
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
    await userEvent.keyboard("{ContextMenu}{ArrowDown}{Enter}");
    expect(log).toEqual(["rename"]);
    expect(menu()).toBeNull();
    expect(document.activeElement).toBe(row);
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
    style.textContent = ".tm-menu { min-width: 233.4px; }";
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

function Custom({ items }: { items: MenuEntry[] }) {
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
        />
      ) : null}
    </>
  );
}

describe("Menu keyboard and reasons", () => {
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
    expect(document.activeElement).toBe(menu());
    await userEvent.keyboard("{Escape}");
    expect(menu()).toBeNull();
    expect(document.activeElement).toBe(anchor.element());
  });

  it("shows both the hint and the reason of an item", async () => {
    const screen = await render(
      <Custom items={[{ label: "Paste", hint: "Ctrl+V", reason: "Clipboard is empty" }]} />,
    );
    await screen.getByRole("button", { name: "Actions" }).click();
    await expect.poll(menu).not.toBeNull();
    const item = screen.getByRole("menuitem", { name: "Paste", exact: true }).element();
    expect(item.textContent).toContain("Clipboard is empty");
    expect(item.textContent).toContain("Ctrl+V");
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
