// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { agentRows, commandName } from "./Launcher.tsx";

it("lists the installed executable and discloses missing agents with their setup action", async () => {
  const inventory = await new FakeInventory().run(null);
  const toggle = vi.fn<() => void>();
  const setup = vi.fn<(url: string) => void>();
  const collapsed = agentRows(inventory, false, toggle, setup);
  expect(collapsed.find((row) => row.label === "Codex")?.hint).toBe("codex");
  expect(commandName("C:\\Tools\\codex.exe")).toBe("codex");
  expect(collapsed.find((row) => row.label === "Claude Code")).toBeUndefined();
  const disclosure = collapsed.find((row) => row.expanded === false)!;
  disclosure.run!();
  expect(toggle).toHaveBeenCalledOnce();
  const expanded = agentRows(inventory, true, toggle, setup);
  expect(expanded.find((row) => row.label === "Claude Code")).toMatchObject({
    reason: "Not installed",
  });
  expanded.find((row) => row.label === "Setup Claude Code")!.run!();
  expect(setup).toHaveBeenCalledExactlyOnceWith("https://code.claude.com/docs/en/setup");
});
