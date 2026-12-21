// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import "@/design/tokens.css";
import "@/design/primitives.css";
import { SettingsDialog } from "@/features/settings-dialog/SettingsDialog.tsx";
import { FakeHostDependencies } from "@/ipc/fake-host-dependencies.ts";
import { SessionCommandError } from "@/ipc/index.ts";
import { FakeInstalls } from "@/ipc/fake-install.ts";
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
const tmux = () => page.getByRole("region", { name: "tmux", exact: true });
const text = (name: string) =>
  page.getByRole("region", { name, exact: true }).element().textContent ?? "";
const button = (name: string) => page.getByRole("button", { name, exact: true });
async function choose(name: string) {
  await button("Settings scope").click();
  await page.getByRole("option", { name: "Host: " + name, exact: true }).click();
}
async function fixture(overrides: Partial<HostDependencyView> = {}) {
  const deps = new FakeHostDependencies();
  const { rows } = await deps.check("h1");
  deps.saved.set(
    "h1",
    rows.map((r) => (r.id === "tmux" ? Object.assign({}, r, overrides) : r)),
  );
  const installs = new FakeInstalls((host, version) => deps.verified(host, version));
  return { deps, installs };
}

describe("Host dependencies in Settings", () => {
  it("uses only the header scope, reads only saved data on selection and offers source instructions for an agent", async () => {
    const { deps, installs } = await fixture();
    const get = vi.spyOn(deps, "get");
    const check = vi.spyOn(deps, "check");
    await render(
      <SettingsDialog
        client={fakeSettings()}
        hosts={hosts}
        dependencies={deps}
        installs={installs}
        onClose={() => undefined}
      />,
    );
    await button("Updates & dependencies").click();
    expect(button("Dependency host").query()).toBeNull();
    await expect.poll(() => get.mock.calls).toEqual([[null]]);
    await choose("Build server");
    await expect.element(tmux().getByText("3.3a", { exact: true })).toBeVisible();
    expect(get).toHaveBeenCalledWith("h1");
    expect(check).not.toHaveBeenCalled();
    expect(installs.calls).toEqual([]);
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
    await render(
      <HostDependenciesSection
        client={deps}
        installs={new FakeInstalls(() => undefined)}
        hosts={hosts}
        scope="h1"
      />,
    );
    const claude = page.getByRole("region", { name: "Claude Code", exact: true });
    await expect.element(page.getByText("Not checked")).toBeVisible();
    expect(claude.element().textContent).not.toMatch(/Installed|unknown/);
    await button("Check dependencies").click();
    await expect.element(claude.getByRole("status")).toHaveTextContent("Update available");
    expect(claude.element().textContent).toContain("Installed 2.1.4, available 2.1.5");
    // An agent CLI updates through its own method: instructions, no Update button.
    expect(claude.getByRole("button", { name: "Update" }).query()).toBeNull();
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
          permission: null,
          compatibility: null,
          reason: null,
          instructions: null,
          checkedMs: now,
          action: null,
        },
        over,
      );
    deps.saved.set("h1", [
      row("tmux", { status: "unconfirmed", reason: "Check the host again." }),
      row("herdr", { status: "unsupported", reason: "Not supported here" }),
      row("claude", { status: "installed", version: null }),
      row("codex", { status: "checkFailed", checkedMs: old }),
      row("opencode", { status: "updateAvailable", version: "1.0", availableVersion: "1.1" }),
      row("gemini", { status: "notInstalled" }),
    ]);
    await render(<HostDependenciesSection client={deps} hosts={hosts} scope="h1" />);
    await expect.element(page.getByText("Unconfirmed", { exact: true })).toBeVisible();
    for (const name of ["tmux", "Herdr Core", "Gemini CLI"]) {
      expect(text(name)).not.toMatch(/Version|Installed|unknown/);
    }
    expect(text("Claude Code")).toContain("Version unknown");
    expect(text("OpenCode")).toContain("Installed 1.0");
    // Only the row read at another time carries its own time.
    expect(text("Codex")).toMatch(/Checked \S/);
    for (const name of ["tmux", "Claude Code", "OpenCode", "Gemini CLI"]) {
      expect(text(name)).not.toContain("Checked");
    }
    // The header's time and Codex's older one: never a repeat of the header's.
    expect(page.getByText(/^Checked /).elements()).toHaveLength(2);
  });

  it("hides the check time while a check runs, and points a found tmux at the check", async () => {
    const deps = new FakeHostDependencies();
    await deps.check("h1");
    deps.saved.set(
      "h1",
      (await deps.get("h1")).rows.map((r) =>
        r.id === "tmux"
          ? Object.assign({}, r, { status: "installed" as const, version: "3.4", action: null })
          : r,
      ),
    );
    const pending = deferred<Awaited<ReturnType<typeof deps.check>>>();
    const client: HostDependenciesClient = {
      get: (h) => deps.get(h),
      check: () => pending.promise,
    };
    await render(
      <HostDependenciesSection
        client={client}
        installs={new FakeInstalls(() => undefined)}
        hosts={hosts}
        scope="h1"
      />,
    );
    await expect.element(tmux()).toBeVisible();
    expect(tmux().getByRole("button", { name: "Update" }).query()).toBeNull();
    await expect.element(page.getByText(/^Checked /)).toBeVisible();
    await button("Check dependencies").click();
    await expect.element(button("Checking…")).toBeVisible();
    expect(page.getByText(/^Checked /).query()).toBeNull();
    pending.resolve(await deps.get("h1"));
    await expect.element(page.getByText(/^Checked /)).toBeVisible();
  });

  it("keeps the old version on check failure and blocks Update while checking and after failure", async () => {
    const { deps, installs } = await fixture();
    const pending = deferred<Awaited<ReturnType<typeof deps.check>>>();
    vi.spyOn(deps, "check").mockReturnValueOnce(pending.promise);
    await render(
      <HostDependenciesSection client={deps} installs={installs} hosts={hosts} scope="h1" />,
    );
    await button("Check dependencies").click();
    await expect
      .element(tmux().getByRole("button", { name: "Update" }))
      .toHaveAttribute("data-reason", "A dependency check is running");
    pending.reject(new Error("Connection dropped"));
    await expect.element(tmux().getByText("Check failed", { exact: true })).toBeVisible();
    await expect.element(tmux().getByText("3.3a", { exact: true })).toBeVisible();
    expect(tmux().getByText("Not installed", { exact: true }).query()).toBeNull();
    await button("Check dependencies").click();
    await expect.element(tmux().getByText("Update available", { exact: true })).toBeVisible();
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
      .element(page.getByText("Connect to Lab to check installed runtimes and agent CLIs."))
      .toBeVisible();
    await expect.element(button("Check dependencies")).toBeDisabled();
    const codex = page.getByRole("region", { name: "Codex", exact: true });
    await codex.getByRole("button", { name: "Open instructions" }).click();
    await expect.element(codex.getByText(/original installation instructions/)).toBeVisible();
    expect(check).not.toHaveBeenCalled();
    expect(page.getByText("Check failed").query()).toBeNull();
  });

  it("keeps supported actions unavailable while offline", async () => {
    const { deps, installs } = await fixture();
    await render(
      <HostDependenciesSection
        client={deps}
        installs={installs}
        hosts={[{ id: "h1", name: "Build server", ssh: true, online: false }]}
        scope="h1"
      />,
    );
    await expect
      .element(tmux().getByRole("button", { name: "Update" }))
      .toHaveAttribute("data-reason", "Host is offline");
    expect(installs.calls).toEqual([]);
  });
  it.each([
    [
      "manual installation",
      { action: null, reason: "Update from the original source" },
      "Update from the original source",
    ],
    [
      "missing permission",
      { action: null, reason: "Passwordless sudo is required" },
      "Passwordless sudo is required",
    ],
    ["no update", { action: null, status: "upToDate" }, "Up to date"],
  ] as const)("blocks an update for %s with the reason", async (_case, row, reason) => {
    const { deps, installs } = await fixture(row);
    await render(
      <HostDependenciesSection client={deps} installs={installs} hosts={hosts} scope="h1" />,
    );
    await expect.element(tmux().getByText(reason)).toBeVisible();
    expect(tmux().getByRole("button", { name: "Update" }).query()).toBeNull();
    expect(installs.calls).toEqual([]);
  });

  it("shows both sessions before Postpone or Update now and reads the verified version and log", async () => {
    const { deps, installs } = await fixture();
    installs.script = {
      sessions: ["editor", "build"],
      log: ["Updating tmux"],
      end: { kind: "succeeded", version: "3.4" },
    };
    await render(
      <HostDependenciesSection client={deps} installs={installs} hosts={hosts} scope="h1" />,
    );
    await tmux().getByRole("button", { name: "Update" }).click();
    await expect.element(page.getByText("These sessions will keep running:")).toBeVisible();
    await expect.element(page.getByText("editor", { exact: true })).toBeVisible();
    await expect.element(page.getByText("build", { exact: true })).toBeVisible();
    await button("Postpone").click();
    expect(installs.calls.some((c) => c.startsWith("run"))).toBe(false);
    await tmux().getByRole("button", { name: "Update" }).click();
    await button("Update now").click();
    await expect.element(button("Done")).toBeVisible();
    await page.getByText("Log", { exact: true }).click();
    await expect.element(page.getByLabelText("Update log")).toBeVisible();
    expect(
      page.getByLabelText("Update log").element().textContent?.trimEnd().split("\n").at(-1),
    ).toBe("Verified tmux 3.4.");
    await button("Done").click();
    await expect.element(tmux().getByRole("status")).toHaveTextContent("Up to date");
    expect(installs.calls.filter((c) => c.startsWith("run"))).toHaveLength(1);
  });

  it("lists sessions at risk before approval and retries a failed update using a fresh update plan", async () => {
    const { deps, installs } = await fixture();
    installs.script = {
      sessionsAtRisk: true,
      sessions: ["work"],
      end: { kind: "failed", message: "Package manager failed", exit: 1 },
    };
    await render(
      <HostDependenciesSection client={deps} installs={installs} hosts={hosts} scope="h1" />,
    );
    await tmux().getByRole("button", { name: "Update" }).click();
    await expect.element(page.getByText("These sessions would be lost:")).toBeVisible();
    await expect.element(page.getByText("work", { exact: true })).toBeVisible();
    await button("Update now").click();
    await expect.element(page.getByText("Package manager failed")).toBeVisible();
    expect((await deps.get("h1")).rows[0]?.version).toBe("3.3a");
    installs.script.end = { kind: "succeeded", version: "3.4" };
    await button("Retry").click();
    await button("Update now").click();
    await button("Done").click();
    await expect.element(tmux().getByRole("status")).toHaveTextContent("Up to date");
    expect(installs.calls.filter((c) => c.startsWith("updatePlan"))).toHaveLength(2);
  });

  it("preserves the saved version when a failed check overtakes the first inventory read", async () => {
    const { deps, installs } = await fixture();
    const first = deferred<Awaited<ReturnType<typeof deps.get>>>();
    vi.spyOn(deps, "get").mockReturnValueOnce(first.promise);
    vi.spyOn(deps, "check").mockRejectedValueOnce(new Error("Connection lost"));
    await render(
      <HostDependenciesSection client={deps} installs={installs} hosts={hosts} scope="h1" />,
    );
    await button("Check dependencies").click();
    await expect.element(tmux().getByRole("status")).toHaveTextContent("Check failed");
    await expect.element(tmux().getByText("3.3a", { exact: true })).toBeVisible();
    first.resolve({ rows: [] });
    await expect.element(tmux().getByRole("status")).toHaveTextContent("Check failed");
  });

  it("rejoins a check after returning to the host and never runs it twice", async () => {
    const { deps, installs } = await fixture();
    const pending = deferred<Awaited<ReturnType<typeof deps.check>>>();
    const check = vi.spyOn(deps, "check").mockReturnValueOnce(pending.promise);
    await render(
      <SettingsDialog
        client={fakeSettings()}
        group="updates"
        dependencies={deps}
        installs={installs}
        hosts={hosts}
        onClose={() => undefined}
      />,
    );
    await choose("Build server");
    await button("Check dependencies").click();
    await choose("Backup");
    await choose("Build server");
    await expect.element(tmux().getByText("3.3a", { exact: true })).toBeVisible();
    await expect
      .element(tmux().getByRole("button", { name: "Update" }))
      .toHaveAttribute("data-reason", "A dependency check is running");
    deps.verified("h1", "3.5");
    pending.resolve(await deps.get("h1"));
    await expect.element(tmux().getByRole("status")).toHaveTextContent("Up to date");
    expect(check).toHaveBeenCalledTimes(1);
  });

  it("postponing an old review leaves a newly claimed run alone", async () => {
    const { deps, installs } = await fixture();
    const stop = deferred<void>();
    installs.script.hold = stop.promise;
    await render(
      <HostDependenciesSection client={deps} installs={installs} hosts={hosts} scope="h1" />,
    );
    await tmux().getByRole("button", { name: "Update" }).click();
    await expect.element(button("Postpone")).toBeVisible();
    const plan = (await installs.status("h1")).plan;
    if (!plan) throw new Error("Missing plan");
    const run = installs.run("h1", plan.id, () => undefined);
    await button("Postpone").click();
    expect((await installs.status("h1")).phase).toBe("running");
    expect(installs.calls).toContain("postpone h1 " + plan.id);
    stop.resolve();
    await run;
  });

  it("preserves the inventory and reveals the operation when another window wins the host slot", async () => {
    const { deps, installs } = await fixture();
    await render(
      <HostDependenciesSection client={deps} installs={installs} hosts={hosts} scope="h1" />,
    );
    await expect.element(tmux().getByRole("status")).toHaveTextContent("Update available");
    await installs.plan("h1", "tmux", "update");
    vi.spyOn(deps, "check").mockRejectedValueOnce(
      new SessionCommandError({
        code: "busy",
        message: "Another operation is active on this host.",
      }),
    );
    await button("Check dependencies").click();
    await expect.element(button("View operation")).toBeVisible();
    await expect.element(tmux().getByRole("status")).toHaveTextContent("Update available");
    await button("View operation").click();
    await expect.element(button("Postpone")).toBeVisible();
    expect(installs.calls.filter((c) => c.startsWith("run"))).toEqual([]);
  });

  it("never creates a plan when a hidden operation disappears before it is reopened", async () => {
    const { deps, installs } = await fixture();
    await installs.plan("h1", "tmux", "update");
    await render(
      <HostDependenciesSection client={deps} installs={installs} hosts={hosts} scope="h1" />,
    );
    await expect.element(button("View operation")).toBeVisible();
    await installs.cancel("h1");
    await button("View operation").click();
    await expect.element(page.getByText(/This operation is no longer active/)).toBeVisible();
    await page
      .getByRole("dialog")
      .getByRole("button", { name: "Close", exact: true })
      .last()
      .click();
    expect(installs.calls).toEqual(["updatePlan h1 tmux", "cancel h1"]);
    await expect
      .element(tmux().getByRole("button", { name: "Update" }))
      .not.toHaveAttribute("aria-disabled", "true");
  });

  it("shows a recovered outcome without a plan and requires a fresh choice", async () => {
    const { deps, installs } = await fixture();
    installs.hold("h1", "Checking the interrupted package manager.");
    installs.script.held = { gone: true, note: "" };
    await render(
      <HostDependenciesSection client={deps} installs={installs} hosts={hosts} scope="h1" />,
    );
    await button("View operation").click();
    await button("Check again").click();
    await expect
      .element(page.getByText("Check dependencies again before choosing an operation."))
      .toBeVisible();
    expect(button("Retry").query()).toBeNull();
    await button("Done").click();
    expect(installs.calls).toEqual(["recheck h1", "dismiss h1"]);
  });

  it("ignores a late check after selecting a different host, and clears a removed selection", async () => {
    const { deps, installs } = await fixture();
    const late = deferred<Awaited<ReturnType<typeof deps.get>>>();
    const client: HostDependenciesClient = { get: (h) => deps.get(h), check: () => late.promise };
    const section = (available: typeof hosts, scope = "h2") => (
      <HostDependenciesSection
        client={client}
        scope={scope}
        hosts={available}
        installs={installs}
      />
    );
    const screen = await render(section(hosts, "h1"));
    await button("Check dependencies").click();
    await screen.rerender(section(hosts));
    late.resolve(await deps.get("h1"));
    // The other host was never checked: its line says no check time at all.
    await expect.element(tmux()).toBeVisible();
    await expect.poll(() => tmux().element().textContent).not.toContain("Checked");
    expect(page.getByText(/^Checked /).query()).toBeNull();
    expect(tmux().getByText("3.3a", { exact: true }).query()).toBeNull();
    await screen.rerender(section(hosts.slice(0, 1)));
    expect(button("Dependency host").query()).toBeNull();
    expect(tmux().query()).toBeNull();
  });
});
