// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import "@/design/tokens.css";
import "@/design/primitives.css";
import { SettingsDialog } from "@/features/settings-dialog/SettingsDialog.tsx";
import { FakeHostDependencies } from "@/ipc/fake-host-dependencies.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import type { HostDependenciesClient, HostDependencyView } from "@/ipc/index.ts";
import { HostDependenciesSection } from "./HostDependenciesSection.tsx";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((ok, fail) => {
    resolve = ok;
    reject = fail;
  });
  return { promise, resolve, reject };
}

const hosts = [
  { id: "h1", name: "Build server", online: true, ssh: true },
  { id: "h2", name: "Backup", online: true, ssh: true },
];
const claude = () => page.getByRole("region", { name: "Claude Code", exact: true });
const text = (name: string) =>
  page.getByRole("region", { name, exact: true }).element().textContent ?? "";
const button = (name: string) => page.getByRole("button", { name, exact: true });
async function choose(name: string) {
  await button("Settings scope").click();
  await page.getByRole("option", { name: "Host: " + name, exact: true }).click();
}
/** Dependencies already checked on h1, where Claude Code has an update. */
async function fixture() {
  const deps = new FakeHostDependencies();
  await deps.check("h1");
  return deps;
}

describe("Host dependencies in Settings", () => {
  it("uses only the header scope, reads only saved data on selection and offers source instructions for an agent", async () => {
    const deps = await fixture();
    const get = vi.spyOn(deps, "get");
    const check = vi.spyOn(deps, "check");
    await render(
      <SettingsDialog
        client={fakeSettings()}
        hosts={hosts}
        dependencies={deps}
        onClose={() => undefined}
      />,
    );
    await button("Updates & dependencies").click();
    expect(button("Dependency host").query()).toBeNull();
    await expect.poll(() => get.mock.calls).toEqual([[null]]);
    await choose("Build server");
    await expect.element(claude().getByText("2.1.4", { exact: true })).toBeVisible();
    expect(get).toHaveBeenCalledWith("h1");
    expect(check).not.toHaveBeenCalled();
    const codex = page.getByRole("region", { name: "Codex", exact: true });
    await codex.getByRole("button", { name: "Open instructions" }).click();
    await expect.element(codex.getByText(/original installation instructions/)).toBeVisible();
    await expect
      .element(codex.getByRole("button", { name: "Hide instructions" }))
      .toHaveAttribute("aria-expanded", "true");
    expect(codex.getByRole("button", { name: "Update" }).query()).toBeNull();
  });

  it("reads an unchecked host as Not checked, then each found CLI against its newest release", async () => {
    const deps = new FakeHostDependencies();
    await render(<HostDependenciesSection client={deps} hosts={hosts} scope="h1" />);
    await expect.element(page.getByText("Not checked")).toBeVisible();
    expect(claude().element().textContent).not.toMatch(/Installed|unknown/);
    await button("Check dependencies").click();
    await expect.element(claude().getByRole("status")).toHaveTextContent("Update available");
    expect(claude().element().textContent).toContain("Installed 2.1.4, available 2.1.5");
    // An agent CLI updates through its own method: instructions, no Update button.
    expect(claude().getByRole("button", { name: "Update" }).query()).toBeNull();
    const gemini = page.getByRole("region", { name: "Gemini CLI", exact: true });
    await expect.element(gemini.getByRole("status")).toHaveTextContent("Installed");
    expect(gemini.element().textContent).toContain("Version 0.73.0");
    const codex = page.getByRole("region", { name: "Codex", exact: true });
    await expect.element(codex.getByRole("status")).toHaveTextContent("Not installed");
    // Said once: the state is not repeated below it, and the check time sits by its button.
    expect(codex.element().textContent?.match(/not installed/gi)).toHaveLength(1);
    expect(codex.element().textContent).not.toContain("Checked");
    await expect.element(page.getByText(/^Checked \S/)).toBeVisible();
  });

  it("names the local target without a second picker", async () => {
    await render(
      <div style={{ width: 260 }}>
        <HostDependenciesSection client={new FakeHostDependencies()} hosts={hosts} />
      </div>,
    );
    await expect.element(page.getByText("Dependencies · This computer")).toBeVisible();
    expect(button("Dependency host").query()).toBeNull();
  });

  it("says each fact once: no version where nothing was found, and only an older check time", async () => {
    const deps = new FakeHostDependencies();
    const now = Date.now();
    const old = now - 3 * 24 * 3600 * 1000;
    const row = (id: string, over: Partial<HostDependencyView>): HostDependencyView =>
      Object.assign(
        {
          id,
          status: "notChecked" as const,
          version: null,
          availableVersion: null,
          source: null,
          reason: null,
          instructions: null,
          checkedMs: now,
        },
        over,
      );
    deps.saved.set("h1", [
      row("claude", { status: "installed", version: null }),
      row("codex", { status: "checkFailed", checkedMs: old }),
      row("opencode", { status: "updateAvailable", version: "1.0", availableVersion: "1.1" }),
      row("gemini", { status: "notInstalled" }),
    ]);
    await render(<HostDependenciesSection client={deps} hosts={hosts} scope="h1" />);
    await expect.element(page.getByText("Not installed", { exact: true })).toBeVisible();
    expect(text("Gemini CLI")).not.toMatch(/Version|Installed|unknown/);
    expect(text("Claude Code")).toContain("Version unknown");
    expect(text("OpenCode")).toContain("Installed 1.0");
    // Only the row read at another time carries its own time.
    expect(text("Codex")).toMatch(/Checked \S/);
    for (const name of ["Claude Code", "OpenCode", "Gemini CLI"]) {
      expect(text(name)).not.toContain("Checked");
    }
    // The header's time and Codex's older one: never a repeat of the header's.
    expect(page.getByText(/^Checked /).elements()).toHaveLength(2);
  });

  it("keeps the old version on check failure and blocks another check while one runs", async () => {
    const deps = await fixture();
    const pending = deferred<Awaited<ReturnType<typeof deps.check>>>();
    vi.spyOn(deps, "check").mockReturnValueOnce(pending.promise);
    await render(<HostDependenciesSection client={deps} hosts={hosts} scope="h1" />);
    await button("Check dependencies").click();
    await expect.element(button("Checking…")).toHaveAttribute("aria-disabled", "true");
    pending.reject(new Error("Connection dropped"));
    await expect.element(claude().getByText("Check failed", { exact: true })).toBeVisible();
    await expect.element(claude().getByText("2.1.4", { exact: true })).toBeVisible();
    expect(claude().getByText("Not installed", { exact: true }).query()).toBeNull();
    await button("Check dependencies").click();
    await expect.element(claude().getByText("Update available", { exact: true })).toBeVisible();
  });

  it("keeps instructions available offline before the first scan", async () => {
    const deps = new FakeHostDependencies();
    const check = vi.spyOn(deps, "check");
    await render(
      <HostDependenciesSection
        client={deps}
        hosts={[{ id: "h1", name: "Lab", ssh: true, online: false }]}
        scope="h1"
      />,
    );
    await expect
      .element(page.getByText("Connect to Lab to check installed agent CLIs."))
      .toBeVisible();
    await expect.element(button("Check dependencies")).toBeDisabled();
    const codex = page.getByRole("region", { name: "Codex", exact: true });
    await codex.getByRole("button", { name: "Open instructions" }).click();
    await expect.element(codex.getByText(/original installation instructions/)).toBeVisible();
    expect(check).not.toHaveBeenCalled();
    expect(page.getByText("Check failed").query()).toBeNull();
  });

  it("preserves the saved version when a failed check overtakes the first inventory read", async () => {
    const deps = await fixture();
    const first = deferred<Awaited<ReturnType<typeof deps.get>>>();
    vi.spyOn(deps, "get").mockReturnValueOnce(first.promise);
    vi.spyOn(deps, "check").mockRejectedValueOnce(new Error("Connection lost"));
    await render(<HostDependenciesSection client={deps} hosts={hosts} scope="h1" />);
    await button("Check dependencies").click();
    await expect.element(claude().getByRole("status")).toHaveTextContent("Check failed");
    await expect.element(claude().getByText("2.1.4", { exact: true })).toBeVisible();
    first.resolve({ rows: [] });
    await expect.element(claude().getByRole("status")).toHaveTextContent("Check failed");
  });

  it("rejoins a check after returning to the host and never runs it twice", async () => {
    const deps = await fixture();
    const pending = deferred<Awaited<ReturnType<typeof deps.check>>>();
    const check = vi.spyOn(deps, "check").mockReturnValueOnce(pending.promise);
    await render(
      <SettingsDialog
        client={fakeSettings()}
        group="updates"
        dependencies={deps}
        hosts={hosts}
        onClose={() => undefined}
      />,
    );
    await choose("Build server");
    await button("Check dependencies").click();
    await choose("Backup");
    await choose("Build server");
    await expect.element(claude().getByText("2.1.4", { exact: true })).toBeVisible();
    await expect.element(button("Checking…")).toHaveAttribute("aria-disabled", "true");
    const { rows } = await deps.get("h1");
    const claudeRow = rows.find((row) => row.id === "claude")!;
    pending.resolve({
      rows: [
        { ...claudeRow, status: "upToDate", version: "2.1.5" },
        ...rows.filter((row) => row !== claudeRow),
      ],
    });
    await expect.element(claude().getByRole("status")).toHaveTextContent("Up to date");
    expect(check).toHaveBeenCalledTimes(1);
  });

  it("ignores a late check after selecting a different host, and clears a removed selection", async () => {
    const deps = await fixture();
    const late = deferred<Awaited<ReturnType<typeof deps.get>>>();
    const client: HostDependenciesClient = { get: (h) => deps.get(h), check: () => late.promise };
    const section = (available: typeof hosts, scope = "h2") => (
      <HostDependenciesSection client={client} scope={scope} hosts={available} />
    );
    const screen = await render(section(hosts, "h1"));
    await button("Check dependencies").click();
    await screen.rerender(section(hosts));
    late.resolve(await deps.get("h1"));
    // The other host was never checked: its line says no check time at all.
    await expect.element(claude()).toBeVisible();
    await expect.poll(() => claude().element().textContent).not.toContain("Checked");
    expect(page.getByText(/^Checked /).query()).toBeNull();
    expect(claude().getByText("2.1.4", { exact: true }).query()).toBeNull();
    await screen.rerender(section(hosts.slice(0, 1)));
    expect(button("Dependency host").query()).toBeNull();
    expect(claude().query()).toBeNull();
  });
});
