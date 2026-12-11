// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import type { PreflightClient } from "@/ipc/index.ts";
import { SettingsDialog } from "./SettingsDialog.tsx";

const key = "agents.defaultRuntime";
const host = { id: "ssh-1", name: "Build", ssh: true };
const picker = "SSH agent session runtime";
const tmux = "Persistent session (tmux)";

describe("agent session runtime", () => {
  it("shows the local foreground runtime separately from the saved SSH default", async () => {
    const client = fakeSettings();
    await client.set(key, "tmux");
    const view = await render(
      <SettingsDialog client={client} hosts={[host]} group="agents" onClose={() => {}} />,
    );
    await expect.element(view.getByText("Local agent sessions")).toBeVisible();
    await expect.element(view.getByText("Plain PTY", { exact: true })).toBeVisible();
    await expect.element(view.getByRole("button", { name: picker })).toHaveTextContent(tmux);
    expect((await client.list()).find((v) => v.id === key)?.value).toEqual({ text: "tmux" });
  });

  it.each([
    "compatible POSIX",
    "Windows SSH",
    "missing",
    "unchecked",
    "unknown version",
    "outdated",
  ] as const)("uses the selected host's cached capability for %s", async (kind) => {
    const client = fakeSettings();
    await client.override(host.id, key, "plain");
    const cache = new FakeInventory();
    const checked = await cache.run(host.id);
    const inventory = structuredClone(checked);
    const os = inventory.probes.find((probe) => probe.group === "os")!;
    const runtimes = inventory.probes.find((probe) => probe.group === "runtimes")!;
    if (kind === "Windows SSH") os.data[0]!.name = "Windows";
    if (kind === "missing") {
      runtimes.status = "notFound";
      runtimes.data = [];
    }
    if (kind === "unchecked") inventory.probes = [];
    if (kind === "unknown version") runtimes.data[0]!.version = null;
    inventory.tmuxControl = {
      enabled: false,
      needsUpdate: kind === "outdated",
      reason:
        kind === "outdated"
          ? "tmux 3.2 or later is required"
          : "An explicit control handshake is required",
    };
    const get = vi.fn<PreflightClient["get"]>().mockResolvedValue(inventory);
    const run = vi.spyOn(cache, "run");
    const view = await render(
      <SettingsDialog
        client={client}
        hosts={[host]}
        host={host.id}
        group="agents"
        preflight={{ get, run, setDefaultShell: cache.setDefaultShell.bind(cache) }}
        onClose={() => {}}
      />,
    );
    await view.getByRole("button", { name: picker }).click();
    const option = view.getByRole("option", { name: /^Persistent session \(tmux\)/u });
    await expect
      .poll(() => option.element().getAttribute("aria-disabled") === "true")
      .toBe(kind !== "compatible POSIX");
    if (kind === "compatible POSIX") {
      await option.click();
      await view.getByRole("button", { name: "Apply", exact: true }).click();
    } else {
      option.element().dispatchEvent(new MouseEvent("click", { bubbles: true }));
      await userEvent.keyboard("{End}{Enter}");
    }
    await expect
      .element(view.getByRole("button", { name: picker }))
      .toHaveTextContent(kind === "compatible POSIX" ? tmux : "Foreground terminal (Plain PTY)");
    const saved = (await client.list(host.id)).find((v) => v.id === key);
    expect(saved?.value).toEqual({ text: kind === "compatible POSIX" ? "tmux" : "plain" });
    expect(get).toHaveBeenCalledWith(host.id);
    expect(run).not.toHaveBeenCalled();
  });

  it("can override an inherited unavailable tmux preference without changing the app default", async () => {
    const client = fakeSettings();
    await client.set(key, "tmux");
    const view = await render(
      <SettingsDialog
        client={client}
        hosts={[host]}
        host={host.id}
        group="agents"
        onClose={() => {}}
      />,
    );
    await view.getByRole("button", { name: "Use foreground terminal" }).click();
    await expect
      .poll(async () => (await client.list(host.id)).find((v) => v.id === key)?.value)
      .toEqual({ text: "plain" });
    expect((await client.list()).find((v) => v.id === key)?.value).toEqual({ text: "tmux" });
  });
});
