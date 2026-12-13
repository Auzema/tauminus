// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";
import { render } from "vitest-browser-react";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { AgentInventory } from "./AgentInventory.tsx";

it("shows Antigravity and hides discovered custom commands after a failed rescan", async () => {
  const client = new FakeInventory();
  const scan = async () => ({
    inventory: await client.run(null),
    error: undefined,
    busy: false,
    rescan: () => {},
    preflight: undefined,
  });
  const view = await render(<AgentInventory check={await scan()} online />);
  await expect.element(view.getByText("Antigravity")).toBeVisible();
  await expect.element(view.getByText("/usr/bin/agy")).toBeVisible();
  await expect.element(view.getByText("/usr/bin/aider")).toBeVisible();
  client.failChecksWith = "No connection";
  await view.rerender(<AgentInventory check={await scan()} online />);
  await expect.element(view.getByText("/usr/bin/aider")).not.toBeInTheDocument();
  await expect
    .element(view.getByRole("alert"))
    .toHaveTextContent("Other CLI check failed. No connection");
});
