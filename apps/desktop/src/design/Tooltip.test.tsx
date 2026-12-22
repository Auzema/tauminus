// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Button, IconButton } from "./Button.tsx";
import { Dialog } from "./Dialog.tsx";
import { More } from "./icons.tsx";
import { across, html, resetTheme, setTheme, THEMES } from "./test-support.tsx";
import { TOOLTIP_DELAY_MS, TOOLTIP_LEAVE_MS, TooltipLayer } from "./Tooltip.tsx";

afterEach(resetTheme);

const sleep = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

/**
 * Two frames: the browser re-sends the last pointer position to whatever is
 * under it after a render, and that stale pointerover would hide a tooltip.
 */
const settle = () =>
  new Promise<void>((resolve) =>
    requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
  );

/** Milliseconds from now until a tooltip is in the document. */
async function shownAfter(start = performance.now()): Promise<number> {
  await expect.poll(tip, { timeout: 2000, interval: 10 }).not.toBeNull();
  return performance.now() - start;
}

const enter = (el: Element) =>
  el.dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "mouse" }));

const tip = () => document.body.querySelector<HTMLElement>('[role="tooltip"]');

it("keeps a hovered icon's label, reason and shortcut current", async () => {
  const view = await render(
    <>
      <TooltipLayer />
      <IconButton icon={<More />} label="Refresh" disabled reason="Refreshing" />
    </>,
  );
  await settle();
  await userEvent.hover(view.getByRole("button", { name: "Refresh" }));
  const help = view.getByRole("tooltip");
  await expect.element(help).toHaveTextContent("Refresh. Refreshing");
  await view.rerender(
    <>
      <TooltipLayer />
      <IconButton icon={<More />} label="Refresh status" kbd="F5" />
    </>,
  );
  await expect.element(help).toHaveTextContent("Refresh statusF5");
  await expect.element(help).not.toHaveTextContent("Refreshing");
});

it("refreshes an open tip when its host is renamed", async () => {
  const view = await render(
    <>
      <TooltipLayer />
      <button data-tip="CLI on dev">Session</button>
    </>,
  );
  await settle();
  const session = view.getByRole("button", { name: "Session" });
  await userEvent.hover(session);
  await expect.element(view.getByRole("tooltip")).toHaveTextContent("CLI on dev");
  session.element().setAttribute("data-tip", "CLI on build");
  await expect.element(view.getByRole("tooltip")).toHaveTextContent("CLI on build");
});

function Page() {
  return (
    <>
      <TooltipLayer />
      <IconButton label="More actions" icon={<More />} kbd="Ctrl+M" />
      <IconButton label="Open terminal" icon={<More />} disabled reason="dev-box is disconnected" />
      <Button disabled reason="Connect the host first">
        Upload
      </Button>
      <Button>Plain</Button>
      <p data-testid="away" style={{ marginTop: 200 }}>
        Away
      </p>
    </>
  );
}

describe("Tooltip", () => {
  it("shows after 800 ms of hover, not before", async () => {
    const screen = await render(<Page />);
    await settle();
    const start = performance.now();
    await userEvent.hover(screen.getByRole("button", { name: "More actions" }));
    await sleep(TOOLTIP_DELAY_MS - 150 - (performance.now() - start));
    expect(tip()).toBeNull();
    const waited = await shownAfter(start);
    // A timer never fires early: the tooltip needed the whole delay.
    expect(waited).toBeGreaterThanOrEqual(TOOLTIP_DELAY_MS - 1);
    expect(tip()?.textContent).toContain("More actions");
    expect(tip()?.textContent).toContain("Ctrl+M");
    expect(TOOLTIP_DELAY_MS).toBe(800);
  });

  it("places row help to the right and clears stale identity on retarget or scroll", async () => {
    const screen = await render(
      <>
        <TooltipLayer />
        <button data-tip-side="right" data-tip="First session">
          First
        </button>
        <br />
        <button data-tip-side="right" data-tip="Second session">
          Second
        </button>
      </>,
    );
    const first = screen.getByRole("button", { name: "First" });
    const second = screen.getByRole("button", { name: "Second" });
    await settle();
    await userEvent.hover(first);
    await shownAfter();
    expect(parseFloat(tip()!.style.left)).toBeGreaterThan(
      first.element().getBoundingClientRect().right,
    );
    await userEvent.hover(second);
    await expect.poll(tip).toBeNull();
    await shownAfter();
    expect(tip()?.textContent).toBe("Second session");
    expect(tip()?.offsetHeight).toBe(23);
    expect(getComputedStyle(tip()!).fontWeight).toBe("400");
    window.dispatchEvent(new Event("scroll"));
    await expect.poll(tip).toBeNull();
  });

  it("cancels pending hover help when the pointer leaves the window", async () => {
    const screen = await render(<Page />);
    await settle();
    const button = screen.getByRole("button", { name: "More actions" });
    await userEvent.hover(button);
    button
      .element()
      .dispatchEvent(new PointerEvent("pointerout", { bubbles: true, pointerType: "mouse" }));
    await sleep(TOOLTIP_DELAY_MS + 100);
    expect(tip()).toBeNull();
  });

  it("keeps the running delay when the pointer meets a new icon in the same control", async () => {
    const screen = await render(<Page />);
    await settle();
    const button = screen.getByRole("button", { name: "More actions" }).element();
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      enter(button);
      vi.advanceTimersByTime(TOOLTIP_DELAY_MS - 100);
      enter(button.querySelector("svg")!);
      vi.advanceTimersByTime(100);
    } finally {
      vi.useRealTimers();
    }
    await expect.poll(tip).not.toBeNull();
  });

  it("does not show for touch, and hides when the pointer leaves", async () => {
    const screen = await render(<Page />);
    await settle();
    const button = screen.getByRole("button", { name: "More actions" });
    // Park the real pointer away from the button so the next hover is a move.
    await userEvent.hover(screen.getByTestId("away"));
    button
      .element()
      .dispatchEvent(new PointerEvent("pointerover", { bubbles: true, pointerType: "touch" }));
    await sleep(TOOLTIP_DELAY_MS + 100);
    expect(tip()).toBeNull();
    await userEvent.hover(button);
    await shownAfter();
    await userEvent.hover(screen.getByTestId("away"));
    await expect.poll(tip).toBeNull();
  });

  it("shows at once on keyboard focus", async () => {
    const screen = await render(<Page />);
    await settle();
    const start = performance.now();
    await userEvent.keyboard("{Tab}");
    expect(document.activeElement).toBe(
      screen.getByRole("button", { name: "More actions" }).element(),
    );
    const waited = await shownAfter(start);
    expect(waited).toBeLessThan(350);
    expect(tip()?.textContent).toContain("More actions");
  });

  it("appends a disabled control's reason", async () => {
    const screen = await render(<Page />);
    await settle();
    await userEvent.hover(screen.getByRole("button", { name: "Open terminal" }));
    await shownAfter();
    expect(tip()?.textContent).toBe("Open terminal. dev-box is disconnected");
  });

  it("appends the reason of a disabled button that has text", async () => {
    const screen = await render(<Page />);
    await settle();
    await userEvent.hover(screen.getByRole("button", { name: /Upload/ }));
    await shownAfter();
    expect(tip()?.textContent).toBe("Upload. Connect the host first");
  });

  it("shows the reason on keyboard focus too, because a disabled button stays focusable", async () => {
    const screen = await render(<Page />);
    await settle();
    await userEvent.keyboard("{Tab}{Tab}");
    expect(document.activeElement).toBe(
      screen.getByRole("button", { name: "Open terminal" }).element(),
    );
    await expect.poll(() => tip()?.textContent).toBe("Open terminal. dev-box is disconnected");
  });

  it("gives a button with visible text and no reason no tooltip", async () => {
    const screen = await render(<Page />);
    await settle();
    await userEvent.hover(screen.getByRole("button", { name: "Plain" }));
    await sleep(TOOLTIP_DELAY_MS + 100);
    expect(tip()).toBeNull();
  });

  it("closes on Escape and stays 8 px inside the window", async () => {
    const screen = await render(<Page />);
    await settle();
    await userEvent.keyboard("{Tab}");
    await shownAfter();
    const r = tip()?.getBoundingClientRect();
    expect(r?.left ?? 0).toBeGreaterThanOrEqual(8);
    expect(r?.right ?? 0).toBeLessThanOrEqual(window.innerWidth - 8);
    await userEvent.keyboard("{Escape}");
    await expect.poll(tip).toBeNull();
    expect(screen.getByRole("button", { name: "More actions" }).element()).toBeTruthy();
  });
});

describe("Tooltip and Escape", () => {
  it("takes the first Escape, so an enclosing dialog closes on the second", async () => {
    let closed = 0;
    await render(
      <>
        <TooltipLayer />
        <Dialog title="Share" onClose={() => (closed += 1)}>
          <Button data-autofocus>Start</Button>
          <IconButton label="More actions" icon={<More />} />
        </Dialog>
      </>,
    );
    await settle();
    await userEvent.keyboard("{Tab}");
    await shownAfter();
    await userEvent.keyboard("{Escape}");
    await expect.poll(tip).toBeNull();
    expect(closed).toBe(0);
    expect(document.body.querySelector('[role="dialog"]')).not.toBeNull();
    await userEvent.keyboard("{Escape}");
    expect(closed).toBe(1);
  });
});

describe("Tooltip and a composing Escape", () => {
  it("lets a composing Escape reach the focused field, then dismisses the tip and the dialog in order", async () => {
    let closed = 0;
    const screen = await render(
      <>
        <TooltipLayer />
        <Dialog title="Share" onClose={() => (closed += 1)}>
          <input aria-label="Name" data-autofocus />
          <IconButton label="More actions" icon={<More />} />
        </Dialog>
      </>,
    );
    await settle();
    const input = screen.getByLabelText("Name");
    expect(document.activeElement).toBe(input.element());
    await userEvent.hover(screen.getByRole("button", { name: "More actions" }));
    await shownAfter();
    let received: KeyboardEvent | undefined;
    input
      .element()
      .addEventListener("keydown", (e) => (received = e instanceof KeyboardEvent ? e : undefined), {
        once: true,
      });
    const composing = new KeyboardEvent("keydown", {
      key: "Escape",
      isComposing: true,
      bubbles: true,
      cancelable: true,
    });
    input.element().dispatchEvent(composing);
    expect(received).toBe(composing);
    expect(composing.defaultPrevented).toBe(false);
    expect(tip()).not.toBeNull();
    expect(closed).toBe(0);
    await userEvent.keyboard("{Escape}");
    await expect.poll(tip).toBeNull();
    expect(closed).toBe(0);
    await userEvent.keyboard("{Escape}");
    expect(closed).toBe(1);
  });
});

describe("Tooltip hover", () => {
  it("stays while the pointer is on it and goes when the pointer leaves both", async () => {
    const screen = await render(<Page />);
    await settle();
    const button = screen.getByRole("button", { name: "More actions" });
    await userEvent.hover(button);
    await shownAfter();
    await userEvent.hover(page.elementLocator(html(tip())));
    await sleep(TOOLTIP_LEAVE_MS + 250);
    expect(tip()).not.toBeNull();
    await userEvent.hover(screen.getByTestId("away"));
    await expect.poll(tip).toBeNull();
  });
});

describe("Tooltip in both themes", () => {
  for (const theme of THEMES) {
    it(`mounts with the ${theme} class`, async () => {
      setTheme(theme);
      await render(<Page />);
      await settle();
      await userEvent.keyboard("{Tab}");
      await shownAfter();
      expect(tip()?.getAttribute("role")).toBe("tooltip");
      expect(getComputedStyle(html(tip())).backgroundColor).not.toBe("rgba(0, 0, 0, 0)");
      const painted = across(() => getComputedStyle(html(tip())).backgroundColor);
      expect(painted.light).not.toBe(painted.dark);
    });
  }
});
