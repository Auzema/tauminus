// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

// The viewport observer needs the same fixed scrim geometry as the app.
import "@/design/tokens.css";
import "@/design/primitives.css";

import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import type { PreflightClient } from "@/ipc/index.ts";
import { SettingsDialog } from "./SettingsDialog.tsx";

const key = "agents.defaultRuntime";
const host = { id: "ssh-1", name: "Build", ssh: true };
const picker = "Default runtime";
const tmux = "tmux";

describe("agent session runtime", () => {
  it.each([false, true])(
    "explains an offline runtime once on both controls (custom %s)",
    async (custom) => {
      const client = fakeSettings();
      if (custom) await client.override(host.id, key, "plain");
      const view = await render(
        <SettingsDialog
          client={client}
          hosts={[{ ...host, online: false }]}
          host={host.id}
          group="agents"
          onClose={() => {}}
        />,
      );
      const reason = "Connect to this host to edit this setting.";
      const control = view.getByRole("button", { name: picker });
      const action = view.getByRole("button", { name: custom ? "Use app value" : "Pin value" });
      await expect.element(control).toHaveAttribute("aria-disabled", "true");
      await expect
        .element(control)
        .toHaveAccessibleDescription(
          /^[\s\S]*Stored on the host Applies in new sessions Connect to this host to edit this setting\.$/u,
        );
      await expect
        .element(control)
        .not.toHaveAccessibleDescription(/Connect to this host.*Connect to this host/u);
      await expect.element(action).toHaveAttribute("aria-disabled", "true");
      await expect.element(action).toHaveAccessibleDescription(reason);
    },
  );

  it("shows only the SSH default in App scope, with no runtime row for This computer", async () => {
    const client = fakeSettings();
    await client.set(key, "tmux");
    const view = await render(
      <SettingsDialog client={client} hosts={[host]} group="agents" onClose={() => {}} />,
    );
    expect(view.getByText("Local agent sessions").query()).toBeNull();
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
    const option = view.getByRole("option", { name: /^tmux/u });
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
      .toHaveTextContent(kind === "compatible POSIX" ? tmux : "Plain terminal");
    const saved = (await client.list(host.id)).find((v) => v.id === key);
    expect(saved?.value).toEqual({ text: kind === "compatible POSIX" ? "tmux" : "plain" });
    expect(get).toHaveBeenCalledWith(host.id);
    expect(run).not.toHaveBeenCalled();
  });

  it("updates tmux availability in both directions after a same-host rescan", async () => {
    const client = fakeSettings();
    await client.override(host.id, key, "plain");
    const preflight = new FakeInventory();
    const found = await preflight.run(host.id);
    const missing = {
      ...found,
      probes: found.probes.map((probe) =>
        probe.group === "runtimes" ? { ...probe, status: "notFound" as const, data: [] } : probe,
      ),
    };
    const get = vi.spyOn(preflight, "get").mockResolvedValue(missing);
    const run = vi
      .spyOn(preflight, "run")
      .mockResolvedValueOnce(found)
      .mockResolvedValueOnce(missing);
    const view = await render(
      <SettingsDialog
        client={client}
        hosts={[host]}
        host={host.id}
        group="agents"
        preflight={preflight}
        onClose={() => {}}
      />,
    );
    const toggle = view.getByRole("button", { name: picker });
    const option = view.getByRole("option", { name: /^tmux/u });
    const rescan = view.getByRole("button", { name: "Rescan" });

    const expectTmuxDisabled = async (disabled: boolean) => {
      await toggle.click();
      await expect
        .poll(() => option.element().getAttribute("aria-disabled") === "true")
        .toBe(disabled);
      await userEvent.keyboard("{Escape}");
    };
    await expectTmuxDisabled(true);
    await rescan.click();
    await expectTmuxDisabled(false);
    await rescan.click();
    await expectTmuxDisabled(true);
    expect(get).toHaveBeenCalledExactlyOnceWith(host.id);
    expect(run.mock.calls).toEqual([[host.id], [host.id]]);
    expect((await client.list(host.id)).find((row) => row.id === key)?.value).toEqual({
      text: "plain",
    });
  });

  it.each([
    ["same host", false],
    ["another scope", false],
    ["returned host", false],
    ["returned host", true],
  ] as const)(
    "keeps the saved Plain PTY override when a rescan invalidates a pending tmux choice (%s, rejected=%s)",
    async (scope, rejected) => {
      const other = { id: "ssh-2", name: "Other", ssh: true };
      const client = fakeSettings();
      await client.override(host.id, key, "plain");
      const preflight = new FakeInventory();
      const override = vi.spyOn(client, "override");
      let stored = await preflight.run(host.id);
      const missing = structuredClone(stored);
      const runtimes = missing.probes.find((probe) => probe.group === "runtimes")!;
      runtimes.status = "notFound";
      runtimes.data = [];
      const otherInventory = await preflight.run(other.id);
      vi.spyOn(preflight, "get").mockImplementation((id) =>
        Promise.resolve(id === host.id ? stored : otherInventory),
      );
      let finishScan!: () => void;
      const scanning = new Promise<void>((resolve) => {
        finishScan = resolve;
      });
      vi.spyOn(preflight, "run").mockImplementationOnce(async () => {
        await scanning;
        if (rejected) throw new Error("SSH connection lost");
        stored = missing;
        return stored;
      });
      const view = await render(
        <SettingsDialog
          client={client}
          hosts={[host, other]}
          host={host.id}
          group="agents"
          preflight={preflight}
          onClose={() => {}}
        />,
      );
      const toggle = view.getByRole("button", { name: picker });
      const option = view.getByRole("option", { name: /^tmux/u });
      await toggle.click();
      await option.click();
      await view.getByRole("button", { name: "Rescan" }).click();
      if (scope !== "same host") {
        await view.getByRole("button", { name: "Settings scope" }).click();
        await view.getByRole("option", { name: "Host: Other" }).click();
      }
      if (scope === "returned host") {
        await view.getByRole("button", { name: "Settings scope" }).click();
        await view.getByRole("option", { name: "Host: Build" }).click();
      }
      const selectedHost = scope === "another scope" ? other : host;
      await expect
        .element(view.getByText(`Edits apply only to ${selectedHost.name}.`, { exact: false }))
        .toBeVisible();
      finishScan();
      await view.getByRole("button", { name: "Apply", exact: true }).click();
      await expect
        .element(
          view.getByText("Applied 0 of 1 settings. 1 could not be saved. Build · Default runtime"),
        )
        .toBeVisible();
      expect(override).not.toHaveBeenCalled();
      expect((await client.list(host.id)).find((row) => row.id === key)?.value).toEqual({
        text: "plain",
      });
    },
  );

  it("ignores a completed rescan for a host the user has left", async () => {
    const other = { id: "ssh-2", name: "Other", ssh: true };
    const client = fakeSettings();
    await client.override(host.id, key, "plain");
    await client.override(other.id, key, "plain");
    const preflight = new FakeInventory();
    const found = await preflight.run(host.id);
    const unchecked = await preflight.get(other.id);
    vi.spyOn(preflight, "get").mockResolvedValue(unchecked);
    let finish!: (value: typeof found) => void;
    const slow = new Promise<typeof found>((resolve) => {
      finish = resolve;
    });
    const run = vi.spyOn(preflight, "run").mockReturnValue(slow);
    const view = await render(
      <SettingsDialog
        client={client}
        hosts={[host, other]}
        host={host.id}
        group="agents"
        preflight={preflight}
        onClose={() => {}}
      />,
    );
    const scan = view.getByRole("button", { name: "Rescan" });
    await scan.click();
    await expect.element(scan).toHaveAttribute("aria-busy", "true");
    await view.getByRole("button", { name: "Settings scope" }).click();
    await view.getByRole("option", { name: "Host: Other" }).click();
    await expect
      .element(view.getByText("Edits apply only to Other.", { exact: false }))
      .toBeVisible();
    await expect.element(view.getByRole("button", { name: "Rescan" })).toBeEnabled();
    finish(found);
    await slow;
    await view.getByRole("button", { name: picker }).click();
    await expect
      .element(view.getByRole("option", { name: /^tmux/u }))
      .toHaveAttribute("aria-disabled", "true");
    expect(run).toHaveBeenCalledExactlyOnceWith(host.id);
  });

  it.each(["request rejection", "failed runtime probe"] as const)(
    "disables tmux after a failed rescan (%s) and preserves the saved choice through recovery",
    async (failure) => {
      const client = fakeSettings();
      await client.override(host.id, key, "tmux");
      const preflight = new FakeInventory();
      await preflight.run(host.id);
      const reason = "SSH connection lost";
      if (failure === "request rejection") {
        vi.spyOn(preflight, "run").mockRejectedValueOnce(new Error(reason));
      } else {
        preflight.failChecksWith = reason;
      }
      const view = await render(
        <SettingsDialog
          client={client}
          hosts={[host]}
          host={host.id}
          group="agents"
          preflight={preflight}
          onClose={() => {}}
        />,
      );
      const toggle = view.getByRole("button", { name: picker });
      const option = view.getByRole("option", { name: /^tmux/u });
      const rescan = view.getByRole("button", { name: "Rescan" });
      await toggle.click();
      await expect
        .poll(() => option.element().getAttribute("aria-disabled") === "true")
        .toBe(false);
      await userEvent.keyboard("{Escape}");

      await rescan.click();
      await toggle.click();
      await expect.element(option).toHaveAttribute("aria-disabled", "true");
      await expect.element(option.getByText(reason, { exact: true })).toBeVisible();
      await userEvent.keyboard("{Escape}");
      await expect.element(toggle).toHaveTextContent(tmux);
      expect((await client.list(host.id)).find((row) => row.id === key)?.value).toEqual({
        text: "tmux",
      });

      preflight.failChecksWith = undefined;
      await rescan.click();
      await toggle.click();
      await expect
        .poll(() => option.element().getAttribute("aria-disabled") === "true")
        .toBe(false);
      await expect.element(toggle).toHaveTextContent(tmux);
    },
  );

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

  it("says the runtime is stored on the host and keeps it when the host is offline", async () => {
    let offline = false;
    const client = fakeSettings(undefined, undefined, { offline: () => offline });
    await client.override(host.id, key, "plain");
    offline = true;
    const preflight = new FakeInventory();
    const found = await preflight.run(host.id);
    vi.spyOn(preflight, "get").mockResolvedValue(found);
    const view = await render(
      <SettingsDialog
        client={client}
        hosts={[host]}
        host={host.id}
        group="agents"
        preflight={preflight}
        onClose={() => {}}
      />,
    );
    await expect.element(view.getByText("Stored on the host")).toBeVisible();
    await view.getByRole("button", { name: picker }).click();
    const option = view.getByRole("option", { name: /^tmux/u });
    await expect.poll(() => option.element().getAttribute("aria-disabled")).not.toBe("true");
    await option.click();
    await view.getByRole("button", { name: "Apply", exact: true }).click();
    await expect.element(view.getByText(/Not saved\. the host is not connected/u)).toBeVisible();
    expect((await client.list(host.id)).find((row) => row.id === key)?.value).toEqual({
      text: "plain",
    });
    // Connected again, the same change reaches the host.
    offline = false;
    await view.getByRole("button", { name: "Apply", exact: true }).click();
    await expect
      .poll(async () => (await client.list(host.id)).find((row) => row.id === key)?.value)
      .toEqual({ text: "tmux" });
  });
});
