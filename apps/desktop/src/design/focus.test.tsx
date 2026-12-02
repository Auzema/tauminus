// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Sheet } from "./Sheet.tsx";
import { resetTheme, setTheme } from "./test-support.tsx";

afterEach(resetTheme);

function Search({ onClose }: { onClose: () => void }) {
  const [query, setQuery] = useState("");
  return (
    <Sheet label="Hosts" onClose={onClose}>
      <input
        type="search"
        aria-label="Search"
        data-autofocus
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={(e) => {
          // Escape clears a query; with none it is left to the layer.
          if (e.key === "Escape" && query) {
            e.preventDefault();
            setQuery("");
          }
        }}
      />
    </Sheet>
  );
}

describe("a layer's Escape", () => {
  it("is used first by a control inside it, then closes the layer", async () => {
    setTheme("light");
    const onClose = vi.fn<() => void>();
    const view = await render(<Search onClose={onClose} />);
    const input = view.getByRole("searchbox", { name: "Search" });
    await userEvent.type(input, "zz");
    await userEvent.keyboard("{Escape}");
    await expect.element(input).toHaveValue("");
    expect(onClose).not.toHaveBeenCalled();
    await userEvent.keyboard("{Escape}");
    expect(onClose).toHaveBeenCalledOnce();
  });

  it("closes the layer at once when no control inside uses it", async () => {
    setTheme("light");
    const onClose = vi.fn<() => void>();
    await render(
      <Sheet label="Plain" onClose={onClose}>
        <button type="button">Item</button>
      </Sheet>,
    );
    await userEvent.keyboard("{Escape}");
    expect(onClose).toHaveBeenCalledOnce();
  });
});
