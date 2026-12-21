// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/design/tokens.css";
import "@/design/primitives.css";
import "@xterm/xterm/css/xterm.css";
import { describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { SettingsDialog } from "./SettingsDialog.tsx";

const host = { id: "ssh-1", name: "Build", ssh: true };
const key = "agents.defaultRuntime";

describe.each([
  { group: "Connections & hosts", action: "Run preflight again" },
  { group: "Terminal", action: "Check environment" },
])("pending SSH runtime on $group", ({ group, action }) => {
  it.each(["after the check", "during the check"] as const)(
    "keeps Plain PTY saved when Apply is clicked %s and tmux is missing",
    async (when) => {
      const client = fakeSettings();
      await client.override(host.id, key, "plain");
      const override = vi.spyOn(client, "override");
      const preflight = new FakeInventory();
      let stored = await preflight.run(host.id);
      const missing = await preflight.run(host.id);
      const runtimes = missing.probes.find((probe) => probe.group === "runtimes")!;
      runtimes.status = "notFound";
      runtimes.data = [];
      missing.tmuxControl = { enabled: false, needsUpdate: false, reason: "tmux is not installed" };

      // Cached reads see the old check until the new scan finishes and publishes its result.
      const get = preflight.get.bind(preflight);
      vi.spyOn(preflight, "get").mockImplementation((id) =>
        id === host.id ? Promise.resolve(stored) : get(id),
      );
      let finish!: () => void;
      const scanning = new Promise<void>((resolve) => {
        finish = resolve;
      });
      const run = vi.spyOn(preflight, "run").mockImplementationOnce(async () => {
        await scanning;
        stored = missing;
        return stored;
      });

      const screen = await render(
        <SettingsDialog
          client={client}
          preflight={preflight}
          hosts={[host]}
          host={host.id}
          group="agents"
          onClose={() => {}}
        />,
      );
      await screen.getByRole("button", { name: "Default runtime" }).click();
      await screen.getByRole("option", { name: /^tmux/u }).click();
      await screen.getByRole("button", { name: group, exact: true }).click();

      const check = screen.getByRole("button", { name: action, exact: true });
      const apply = screen.getByRole("button", { name: "Apply", exact: true });
      await check.click();
      await expect.element(check).toHaveAttribute("aria-busy", "true");
      expect(run).toHaveBeenCalledExactlyOnceWith(host.id);
      if (when === "during the check") await apply.click();
      finish();
      await expect.element(check).toBeEnabled();
      if (when === "after the check") await apply.click();

      await expect.element(screen.getByText(/^Applied \d/u)).toBeVisible();
      expect((await client.list(host.id)).find((row) => row.id === key)).toMatchObject({
        source: "host",
        value: { text: "plain" },
      });
      expect(override).not.toHaveBeenCalled();
      await expect.element(apply).toBeEnabled();
    },
  );
});
