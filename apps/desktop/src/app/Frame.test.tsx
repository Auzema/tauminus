// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useRef, useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { resetTheme, setTheme } from "@/design/test-support.tsx";

import { Frame, type FrameProps } from "./Frame.tsx";
import { INSPECTOR_WIDTH, MAIN_MIN, SIDEBAR_WIDTH } from "./frame.ts";

afterEach(resetTheme);

function frame(over: Partial<FrameProps> = {}): FrameProps {
  return {
    sidebar: <nav aria-label="Hosts">hosts</nav>,
    children: <div>work</div>,
    status: { kind: "local" },
    sidebarOpen: true,
    onSidebarOpenChange: () => {},
    menu: [],
    onSearch: () => {},
    navSheet: false,
    onNavSheetChange: () => {},
    ...over,
  };
}

const currentMode = () =>
  document.querySelector("[data-frame-mode]")?.getAttribute("data-frame-mode");

/** A frame that keeps its sheet state, as the shell does. */
function Harness(props: Partial<FrameProps>) {
  const [sheet, setSheet] = useState(false);
  return <Frame {...frame(props)} navSheet={sheet} onNavSheetChange={setSheet} />;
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

  it("has a header with the toggles and search, a body with the three slots, and a status bar", async () => {
    const { view } = await at(1400, {
      inspector: <aside aria-label="Inspector">files</aside>,
    });
    await expect.element(view.getByRole("banner")).toBeVisible();
    await expect.element(view.getByRole("button", { name: "Hide sidebar" })).toBeVisible();
    await expect.element(view.getByRole("button", { name: "tauminus" })).toBeVisible();
    await expect.element(view.getByRole("button", { name: "Search commands" })).toBeVisible();
    await expect.element(view.getByRole("button", { name: "Hide Inspector" })).toBeVisible();
    await expect.element(view.getByRole("navigation", { name: "Hosts" })).toBeVisible();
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

  it("docks the sidebar when asked and drops it when not", async () => {
    const open: boolean[] = [];
    const { view } = await at(1200, {
      onSidebarOpenChange: (v) => open.push(v),
    });
    await userEvent.click(view.getByRole("button", { name: "Hide sidebar" }));
    expect(open).toEqual([false]);
    await view.rerender(
      <div style={{ width: 1200, height: 600 }}>
        <Harness sidebarOpen={false} />
      </div>,
    );
    expect(document.querySelector('nav[aria-label="Hosts"]')).toBeNull();
  });

  it("shows the sidebar as a sheet in a narrow window and puts it away on Escape", async () => {
    const { view, mode } = await at(500);
    await vi.waitFor(() => expect(mode()).toBe("narrow"));
    expect(document.querySelector('nav[aria-label="Hosts"]')).toBeNull();
    await userEvent.click(view.getByRole("button", { name: "Show sidebar" }));
    await expect.element(view.getByRole("dialog", { name: "Sidebar" })).toBeVisible();
    await expect.element(view.getByRole("navigation", { name: "Hosts" })).toBeVisible();
    await userEvent.keyboard("{Escape}");
    expect(document.querySelector('[role="dialog"]')).toBeNull();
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
    await userEvent.click(view.getByRole("button", { name: "Show sidebar" }));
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
