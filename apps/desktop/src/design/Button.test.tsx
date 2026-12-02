// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import { unnamedButtons } from "./audit.ts";
import { Button, IconButton, Spinner } from "./Button.tsx";
import { More } from "./icons.tsx";
import { across, html, must, resetTheme, setTheme, THEMES } from "./test-support.tsx";

afterEach(() => {
  resetTheme();
  vi.restoreAllMocks();
});

const visible = (el: Element | null) => (el ? getComputedStyle(el).display !== "none" : false);

describe("busy Button", () => {
  it("shows the spinner beside its text and keeps the text", async () => {
    const screen = await render(<Button busy>Save</Button>);
    const button = screen.getByRole("button", { name: "Save" });
    await expect.element(button).toHaveAttribute("aria-busy", "true");
    const el = button.element();
    expect(el.querySelector(".tm-btn-text")?.textContent).toBe("Save");
    const spinner = el.querySelector(".tm-spinner");
    expect(spinner).not.toBeNull();
    expect(visible(el.querySelector(".tm-spinner-arc"))).toBe(true);
    expect(visible(el.querySelector(".tm-spinner-mark"))).toBe(false);
    // Beside the text, not over it.
    const box = spinner?.getBoundingClientRect();
    const text = el.querySelector(".tm-btn-text")?.getBoundingClientRect();
    expect(box?.right ?? 0).toBeLessThanOrEqual(text?.left ?? 0);
  });

  it("keeps the same text before and during the work", async () => {
    const screen = await render(<Button>Save</Button>);
    const before = screen.getByRole("button").element().textContent;
    await screen.rerender(<Button busy>Save</Button>);
    expect(screen.getByRole("button").element().textContent).toBe(before);
  });

  it("is 16 px or less and turns by transform only", async () => {
    const screen = await render(<Button busy>Save</Button>);
    const arc = must(screen.getByRole("button").element().querySelector(".tm-spinner-arc"));
    const style = getComputedStyle(arc);
    expect(style.animationName).toBe("tm-spin");
    expect(style.animationIterationCount).toBe("infinite");
    // The wrapper is measured: the arc inside is turning, so its own box swells.
    const box = must(arc.closest(".tm-spinner")).getBoundingClientRect();
    expect(box.width).toBeLessThanOrEqual(16);
    expect(box.height).toBeLessThanOrEqual(16);
    const keyframes = Array.from(document.styleSheets)
      .flatMap((sheet) => Array.from(sheet.cssRules))
      .flatMap((rule) => (rule instanceof CSSLayerBlockRule ? Array.from(rule.cssRules) : [rule]))
      .filter(
        (rule): rule is CSSKeyframesRule =>
          rule instanceof CSSKeyframesRule && rule.name === "tm-spin",
      );
    expect(keyframes).toHaveLength(1);
    const props = [...(keyframes[0]?.cssRules ?? [])]
      .filter((frame): frame is CSSKeyframeRule => frame instanceof CSSKeyframeRule)
      .flatMap((frame) => Array.from(frame.style));
    expect(new Set(props)).toEqual(new Set(["transform"]));
  });

  it("shows a static mark and the same text under data-motion=reduced", async () => {
    document.documentElement.setAttribute("data-motion", "reduced");
    const screen = await render(<Button busy>Save</Button>);
    const el = screen.getByRole("button").element();
    expect(visible(el.querySelector(".tm-spinner-arc"))).toBe(false);
    expect(visible(el.querySelector(".tm-spinner-mark"))).toBe(true);
    expect(getComputedStyle(must(el.querySelector(".tm-spinner-arc"))).animationName).toBe("none");
    expect(el.querySelector(".tm-btn-text")?.textContent).toBe("Save");
  });

  it("ignores clicks while busy or unavailable and explains why", async () => {
    const clicks: string[] = [];
    const screen = await render(
      <>
        <Button busy onClick={() => clicks.push("busy")}>
          Saving
        </Button>
        <Button disabled reason="Connect the host first" onClick={() => clicks.push("off")}>
          Upload
        </Button>
      </>,
    );
    html(screen.getByRole("button", { name: "Saving" }).element()).click();
    html(screen.getByRole("button", { name: /Upload/ }).element()).click();
    expect(clicks).toEqual([]);
    const off = screen.getByRole("button", { name: /Upload/ });
    await expect.element(off).toHaveAttribute("aria-disabled", "true");
    expect(off.element().getAttribute("data-reason")).toBe("Connect the host first");
    const described = document.getElementById(off.element().getAttribute("aria-describedby") ?? "");
    expect(described?.textContent).toBe("Connect the host first");
  });

  it("logs an error when the busy mark is placed inside a terminal surface", async () => {
    const error = vi.spyOn(console, "error").mockImplementation(() => undefined);
    await render(
      <div className="xterm">
        <Spinner />
      </div>,
    );
    expect(error).toHaveBeenCalledWith(expect.stringContaining("terminal surface"));
  });
});

describe("descriptions", () => {
  it("keeps a caller's aria-describedby next to the reason", async () => {
    const screen = await render(
      <>
        <p id="help">Needs a host</p>
        <Button disabled reason="Connect first" aria-describedby="help">
          Upload
        </Button>
        <IconButton
          label="Open"
          icon={<More />}
          disabled
          reason="No session"
          aria-describedby="help"
        />
      </>,
    );
    for (const [name, reason] of [
      ["Upload", "Connect first"],
      ["Open", "No session"],
    ] as const) {
      const ids = (
        screen
          .getByRole("button", { name, exact: true })
          .element()
          .getAttribute("aria-describedby") ?? ""
      ).split(" ");
      expect(ids).toHaveLength(2);
      expect(ids.map((id) => document.getElementById(id)?.textContent)).toEqual([
        "Needs a host",
        reason,
      ]);
    }
  });
});

describe("accessible names", () => {
  it("an icon-only button without aria-label is reported, one with a label is not", async () => {
    const screen = await render(
      <>
        <button type="button" data-testid="bare">
          <More />
        </button>
        <IconButton label="More actions" icon={<More />} />
        <Button>Save</Button>
      </>,
    );
    const found = unnamedButtons(document.body);
    expect(found.map((el) => el.dataset["testid"])).toEqual(["bare"]);
    await expect.element(screen.getByRole("button", { name: "More actions" })).toBeVisible();
  });
});

describe("Button in both themes", () => {
  for (const theme of THEMES) {
    it(`mounts every variant with the ${theme} class`, async () => {
      setTheme(theme);
      const screen = await render(
        <>
          <Button variant="primary">Primary</Button>
          <Button>Secondary</Button>
          <Button variant="danger">Danger</Button>
          <Button variant="ghost">Ghost</Button>
          <Button busy>Busy</Button>
          <IconButton label="More" icon={<More />} pressed />
        </>,
      );
      await expect.element(screen.getByRole("button", { name: "Primary" })).toBeVisible();
      const primary = screen.getByRole("button", { name: "Primary" }).element();
      expect(getComputedStyle(primary).backgroundColor).not.toBe("rgba(0, 0, 0, 0)");
      const painted = across(() => getComputedStyle(primary).backgroundColor);
      expect(painted.light).not.toBe(painted.dark);
      await expect
        .element(screen.getByRole("button", { name: "More" }))
        .toHaveAttribute("aria-pressed", "true");
      expect(getComputedStyle(document.documentElement).colorScheme).toBe(theme);
    });
  }
});
