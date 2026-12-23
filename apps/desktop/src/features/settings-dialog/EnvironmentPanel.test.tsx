// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { beforeEach, describe, expect, it } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import "@/design/tokens.css";
import "@/design/primitives.css";
import { TooltipLayer } from "@/design/Tooltip.tsx";
import { FakeInventory, fakeInventory, fakePreflight } from "@/ipc/fake-preflight.ts";
import type { InventoryView, PreflightClient } from "@/ipc/index.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";

import { SettingsDialog } from "./SettingsDialog.tsx";

const HOSTS = [
  { id: "h1", name: "dev-box", ssh: true },
  { id: "h2", name: "router", ssh: false },
];

beforeEach(() => fakeInventory.reset());

function open(host?: string) {
  return render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={HOSTS}
      group="terminal"
      host={host}
      preflight={fakePreflight()}
      onClose={() => undefined}
    />,
  );
}

describe("Terminal group environment", () => {
  it("keeps agent probes in Agents and sessions, away from shell details", async () => {
    await render(
      <SettingsDialog
        client={fakeSettings()}
        hosts={HOSTS}
        group="terminal"
        preflight={new FakeInventory()}
        onClose={() => undefined}
      />,
    );
    await page.getByRole("button", { name: "Check environment" }).click();
    const list = page.getByRole("list", { name: "Environment of This computer" });
    await expect.element(list.getByText("Shells", { exact: true })).toBeVisible();
    expect(list.element().textContent).not.toMatch(/Codex|OpenCode|agents not installed/);
  });

  it("explains the connection prerequisite without probing an offline host", async () => {
    const client = new FakeInventory();
    await render(
      <SettingsDialog
        client={fakeSettings()}
        hosts={[{ id: "h1", name: "Lab", online: false, ssh: true }]}
        group="terminal"
        host="h1"
        preflight={client}
        onClose={() => undefined}
      />,
    );
    await expect.element(page.getByRole("button", { name: "Check environment" })).toBeDisabled();
    await expect
      .element(page.getByText("Connect to Lab to check the environment.").first())
      .toBeVisible();
    expect(client.now).toBe(1_700_000_000_000);
  });

  it("reads help without checking the host or changing the shell", async () => {
    const client = new FakeInventory();
    await render(
      <>
        <TooltipLayer />
        <SettingsDialog
          client={fakeSettings()}
          hosts={HOSTS}
          group="terminal"
          preflight={client}
          onClose={() => undefined}
        />
      </>,
    );
    const tooltip = page.getByRole("tooltip");
    await expect.element(page.getByText("Check which shells are available.")).toBeVisible();
    const shell = page.getByText("Default shell", { exact: true }).element().closest(".tm-set-row");
    expect(shell?.textContent).not.toContain("This device only");
    expect(client.now).toBe(1_700_000_000_000);
    await page.getByRole("button", { name: "Check environment" }).click();
    await expect.element(page.getByText("Used for new terminals.")).toBeVisible();
    expect(shell?.textContent).not.toContain("This device only");
    const before = await client.get(null);
    const section = page.getByRole("button", { name: "About this environment" });
    await section.click();
    await expect.element(tooltip).toHaveTextContent("What the last check found on This computer.");
    await userEvent.keyboard("{Escape}");
    await expect.element(tooltip).not.toBeInTheDocument();
    await expect.element(section).toHaveFocus();
    await page.getByRole("button", { name: "/bin/bash", exact: true }).click();
    await expect.element(tooltip).toHaveTextContent("/bin/bash");
    expect(await client.get(null)).toEqual(before);
    expect(client.now).toBe(1_700_000_001_000);
  });

  it("can choose cmd when Windows uses its system default and only cmd was inventoried", async () => {
    const cmd = String.raw`C:\Windows\System32\cmd.exe`;
    const checked = await new FakeInventory().run(null);
    const shells = checked.probes.find((probe) => probe.group === "shells")!;
    let inventory: InventoryView = {
      ...checked,
      defaultShell: null,
      agents: null,
      products: [],
      probes: [
        {
          ...shells,
          data: [{ ...shells.data[0]!, name: "cmd.exe", path: cmd, login: true, version: null }],
        },
      ],
    };
    const client: PreflightClient = {
      get: async () => inventory,
      run: async () => inventory,
      setDefaultShell: async (host, path) => {
        expect(host).toBeNull();
        inventory = { ...inventory, defaultShell: path };
        return inventory;
      },
    };
    await render(
      <SettingsDialog
        client={fakeSettings()}
        hosts={HOSTS}
        group="terminal"
        preflight={client}
        onClose={() => undefined}
      />,
    );
    const picker = page.getByRole("button", { name: "Default shell", exact: true });
    await expect.element(picker).toHaveTextContent("System default");
    await picker.click();
    await page.getByRole("option", { name: "cmd", exact: true }).click();
    await expect.poll(() => inventory.defaultShell).toBe(cmd);
    await expect.element(picker).toHaveTextContent("cmd");
    await picker.click();
    await page.getByRole("option", { name: "System default", exact: true }).click();
    await expect.poll(() => inventory.defaultShell).toBeNull();
    await expect.element(picker).toHaveTextContent("System default");
  });

  it("reads the stored inventory without checking, then shows what a check found", async () => {
    await open();
    await expect.element(page.getByText("Check which shells are available.")).toBeVisible();
    expect(fakeInventory.now).toBe(1_700_000_000_000);
    await page.getByRole("button", { name: "Check environment" }).click();
    const list = page.getByRole("list", { name: "Environment of This computer" });
    await expect.element(list.getByText("Shells")).toBeVisible();
    await expect.element(page.getByText(/^Checked /)).toBeVisible();
  });

  it("shows a failed check with its reason and keeps the last known shells", async () => {
    await open();
    await page.getByRole("button", { name: "Check environment" }).click();
    await expect.element(page.getByText("Shells")).toBeVisible();
    fakeInventory.failChecksWith = "connection refused";
    await page.getByRole("button", { name: "Check environment" }).click();
    await expect.element(page.getByText("Check failed").first()).toBeVisible();
    await expect.element(page.getByText("connection refused").first()).toBeVisible();
    const list = page.getByRole("list", { name: "Environment of This computer" });
    await expect.element(list.getByText("bash", { exact: true })).toBeVisible();
  });

  it("keeps each host's inventory apart", async () => {
    await fakePreflight().run(null);
    await open("h1");
    await expect.element(page.getByText("Check which shells are available.")).toBeVisible();
  });

  it("offers no check for a non-SSH host", async () => {
    await open("h2");
    await expect.element(page.getByText(/is not an SSH host/)).toBeVisible();
  });

  it("labels a fact kept from an earlier check with its own time, and not a fresh one", async () => {
    const view: InventoryView = {
      defaultShell: null,
      agents: null,
      products: [],
      probes: [
        {
          group: "shells",
          status: "found",
          reason: "no account entry: the login shell is unverified",
          checkedMs: 2_000_000,
          observedMs: 2_000_000,
          data: [
            {
              name: "bash",
              path: "/bin/bash",
              version: "5.2",
              signedIn: "unknown",
              login: false,
              args: [],
              observedMs: 2_000_000,
            },
            {
              name: "zsh",
              path: "/opt/x/zsh",
              version: "5.9",
              signedIn: "unknown",
              login: true,
              args: [],
              observedMs: 1_000_000,
            },
          ],
        },
      ],
    };
    const client: PreflightClient = {
      get: () => Promise.resolve(view),
      run: () => Promise.resolve(view),
      setDefaultShell: () => Promise.resolve(view),
    };
    await render(
      <SettingsDialog
        client={fakeSettings()}
        hosts={HOSTS}
        group="terminal"
        preflight={client}
        onClose={() => undefined}
      />,
    );
    await page.getByText("Environment", { exact: true }).click();
    // A fact kept from an earlier check names its own time in its tooltip; a fresh one does not.
    await expect.element(page.getByText("zsh", { exact: true })).toBeVisible();
    expect(tip("zsh")).toMatch(/last seen/);
    expect(tip("bash")).not.toMatch(/last seen/);
  });
});

/** The tooltip of the found item named `name`. */
const tip = (name: string) =>
  page.getByText(name, { exact: true }).element().closest("[data-tip]")?.getAttribute("data-tip");
