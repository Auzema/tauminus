// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";

import { groupRows, type ListedAgent } from "@/features/agents/agents-list.ts";
import { fakeStartOrder } from "@/ipc/fake-agents.ts";
import { PhoneFrame } from "@/app/PhoneFrame.tsx";
import "@/app/styles.css";
import { PhoneHeader } from "./PhoneHeader.tsx";
import { SUB_SCREENS, type MainScreen, type SubScreen } from "./phone-routes.ts";

function agent(
  id: string,
  activity: ListedAgent["activity"],
  result: ListedAgent["result"],
): ListedAgent {
  return {
    key: { hostId: null, instance: "local", runtimeId: id },
    cli: "codex",
    projectId: null,
    activity,
    result,
    inputKind: null,
    question: null,
    askedMs: null,
    source: null,
    stale: false,
    changedMs: 0,
    confirmedMs: 0,
    attached: false,
    unseen: false,
    resultSerial: "0",
    cancelReport: 0,
    conversation: null,
    tracked: "test",
    pane: null,
    startOrder: fakeStartOrder(0),
  };
}

afterEach(() => {
  document.documentElement.removeAttribute("data-motion");
});

describe("Phone screen headers", () => {
  it("keeps the terminal compact", async () => {
    const view = await render(<PhoneHeader screen="Terminal" title="Build shell" />);
    const title = view.getByRole("heading", { name: "Build shell" }).element();
    expect(getComputedStyle(title).fontSize).toBe("16px");
    expect(title.closest(".tm-screen-head")?.getBoundingClientRect().height).toBe(56);
  });

  it.each([
    ["Agents", <PhoneHeader key="Agents" screen="Agents" groups={[]} />],
    [
      "Hosts",
      <PhoneHeader
        key="Hosts"
        screen="Hosts"

        hosts={0}
        connected={0}
        onAdd={() => {}}
      />,
    ],
    ["More", <PhoneHeader key="More" screen="More" />],
  ] as const)("gives %s a large title", async (name, header) => {
    const view = await render(header);
    const title = view.getByRole("heading", { name }).element();
    expect(getComputedStyle(title).fontSize).toBe("28px");
  });

  it("uses the list's actual groups, including failed idle agents", async () => {
    const groups = groupRows([
      agent("a", "idle", "failed"),
      agent("b", "needsInput", null),
      agent("c", "working", null),
    ]);
    const view = await render(<PhoneHeader screen="Agents" groups={groups} />);
    await expect.element(view.getByText("2 need attention")).toBeVisible();
    await expect.element(view.getByText("1 running")).toBeVisible();
    await view.rerender(
      <PhoneHeader screen="Agents" groups={groupRows([agent("c", "idle", null)])} />,
    );
    expect(view.getByText("1 running").query()).toBeNull();
  });

  it("collapses on the frame main and preserves the scroll range of a short list", async ({
    onTestFinished,
  }) => {
    const { innerWidth, innerHeight } = window;
    onTestFinished(() => page.viewport(innerWidth, innerHeight));
    await page.viewport(390, 844);
    document.documentElement.setAttribute("data-motion", "reduced");
    const view = await render(
      <PhoneFrame
        active="Hosts"
        header={<PhoneHeader screen="Hosts" hosts={2} connected={1} onAdd={() => {}} />}
        needsInput={0}
        onNavigate={() => {}}
      >
        <div style={{ height: 168 }}>List end</div>
      </PhoneFrame>,
    );
    const title = view.getByRole("heading", { name: "Hosts" }).element();
    const banner = view.getByRole("banner").element();
    const main = view.getByRole("main", { name: "Hosts" }).element();
    const frame = main.parentElement!;
    frame.style.height = "230px";
    expect(main.matches("main.tm-phone-main")).toBe(true);
    expect(getComputedStyle(main).overflowY).toBe("auto");
    expect(banner.nextElementSibling).toBe(main);
    const range = main.scrollHeight - main.clientHeight;
    expect(range).toBeGreaterThan(40);
    main.scrollTop = 40;
    await new Promise<void>((done) => requestAnimationFrame(() => done()));
    expect(banner.getAttribute("data-collapsed")).toBe("false");
    main.scrollTop = 41;
    await expect.poll(() => banner.getAttribute("data-collapsed")).toBe("true");
    expect(main.scrollTop).toBe(41);
    expect(main.scrollHeight - main.clientHeight).toBe(range);
    expect(banner.getBoundingClientRect().height).toBe(52);
    expect(getComputedStyle(title).transitionDuration).toBe("0s");
    const rect = title.getBoundingClientRect(),
      bar = banner.getBoundingClientRect();
    expect(Math.abs((rect.left + rect.right - bar.left - bar.right) / 2)).toBeLessThanOrEqual(1);
    main.scrollTop = 40;
    await expect.poll(() => banner.getAttribute("data-collapsed")).toBe("false");
    expect(getComputedStyle(title).fontSize).toBe("28px");
  });

  it("sizes the Add host target and opens the supplied action", async () => {
    document.documentElement.setAttribute("data-motion", "reduced");
    const add = vi.fn<() => void>();
    const view = await render(<PhoneHeader screen="Hosts" hosts={3} connected={1} onAdd={add} />);
    await expect.element(view.getByText("3 hosts, 1 connected")).toBeVisible();
    const action = view.getByRole("button", { name: "Add host" });
    expect(action.element().getBoundingClientRect().width).toBeGreaterThanOrEqual(44);
    expect(action.element().getBoundingClientRect().height).toBeGreaterThanOrEqual(44);
    await action.click();
    expect(add).toHaveBeenCalledTimes(1);
  });

  const expectedParent = {
    "New tab": "Terminal",
    Tabs: "Terminal",
    Compose: "Terminal",
    "Needs input": "Agents",
    "Host settings": "Hosts",
    Files: "More",
    Changes: "More",
    Ports: "More",
    Transfers: "More",
    Preview: "More",
    "Host tools": "More",
    Settings: "More",
    "Session sharing": "More",
    Start: "More",
  } satisfies Record<SubScreen, MainScreen>;
  it.each(SUB_SCREENS)("returns from %s via a named, touch-sized back action", async (screen) => {
    const parent = expectedParent[screen];
    const back = vi.fn<(parent: MainScreen) => void>();
    const view = await render(<PhoneHeader screen={screen} onBack={back} />);
    const button = view.getByRole("button", { name: `Back to ${parent}` });
    const rect = button.element().getBoundingClientRect();
    expect(rect.width).toBeGreaterThanOrEqual(44);
    expect(rect.height).toBeGreaterThanOrEqual(44);
    expect(button.element().closest(".tm-screen-head")?.getBoundingClientRect().height).toBe(52);
    await button.click();
    expect(back).toHaveBeenCalledWith(parent);
  });
});
