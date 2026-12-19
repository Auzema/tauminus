// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { createRef } from "react";
import { expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import { WindowedRows } from "./WindowedRows.tsx";

it("shares one observer and keeps keyboard focus and selection across a long scroll", async () => {
  const observe = vi.spyOn(IntersectionObserver.prototype, "observe");
  const unobserve = vi.spyOn(IntersectionObserver.prototype, "unobserve");
  const scroller = createRef<HTMLDivElement>();
  try {
    const view = await render(
      <div ref={scroller} style={{ overflow: "auto", height: 120 }}>
        <WindowedRows
          rows={Array.from({ length: 5000 }, (_, i) => i)}
          activeIndex={2000}
          scroller={scroller}
          estimatedRowHeight={24}
          renderRow={(i) => (
            <button key={i} style={{ display: "block", height: 24 }}>
              Row {i}
            </button>
          )}
        />
      </div>,
    );
    const list = scroller.current!;
    expect(new Set(observe.mock.contexts).size).toBe(1);
    expect(observe.mock.calls.length).toBeGreaterThan(1);
    const first = view.getByRole("button", { name: "Row 0", exact: true });
    await first.click();
    list.scrollTop = list.scrollHeight;
    await expect.element(view.getByRole("button", { name: "Row 4999" })).toBeVisible();
    await expect.element(first).toHaveFocus();
    await expect.element(view.getByRole("button", { name: "Row 2000" })).toBeInTheDocument();
    await view.unmount();
    expect(unobserve.mock.calls.length).toBe(observe.mock.calls.length);
  } finally {
    observe.mockRestore();
    unobserve.mockRestore();
  }
});
