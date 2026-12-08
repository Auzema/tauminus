// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { AboutDiagnostics } from "./AboutDiagnostics.tsx";

const report = () =>
  page.getByLabelText("Diagnostics", { exact: true }).element().textContent ?? "";

function fixture() {
  const hosts = fakeHosts();
  const vault = fakeVault();
  const writeText = vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined);
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts,
    vault,
    root: document.documentElement,
    userAgent: "test",
    storage: localStorage,
    clipboard: { readText: async () => "", writeText },
  });
  return { hosts, vault, shell, writeText };
}

it("keeps saved identity and host details out of displayed and copied diagnostics", async () => {
  const { shell, writeText } = fixture();
  const master = "fixture-228-master";
  const identity = {
    name: "fixture-228-identity",
    user: "fixture-228-user",
    password: "fixture-228-password",
    privateKey: "fixture-228-private-key",
  };
  const host = {
    label: "fixture-228-host",
    address: "fixture-228.example.test",
    protocol: "ssh" as const,
  };
  try {
    await shell.vault.create(master);
    await shell.vault.saveIdentity(identity);
    await shell.hosts.saveHost(host);
    expect(shell.vault.getSnapshot().identities).toMatchObject([
      { name: identity.name, user: identity.user, hasPassword: true, hasKey: true },
    ]);
    await render(<AboutDiagnostics shell={shell} />);
    await page.getByRole("button", { name: "View diagnostics" }).click();
    await expect.poll(report).toContain("Identities: 1");
    expect(report()).toContain("Hosts: 1 (1 SSH)");
    await page.getByRole("button", { name: "Copy diagnostics" }).click();
    await expect.poll(() => writeText.mock.calls).toEqual([[report()]]);
    for (const value of [master, ...Object.values(identity), host.label, host.address]) {
      expect(report()).not.toContain(value);
    }
  } finally {
    shell.dispose();
  }
});

it.each(["View", "Copy"])(
  "%s detects a native idle lock without refocusing or reopening About",
  async (action) => {
    const { vault, shell, writeText } = fixture();
    try {
      await shell.vault.create("test vault password");
      await shell.vault.saveIdentity({ name: "Private identity" });
      await render(<AboutDiagnostics shell={shell} />);
      await page.getByRole("button", { name: "View diagnostics" }).click();
      await expect.poll(report).toContain("Identities: 1");
      if (action === "View") await page.getByRole("button", { name: "Hide diagnostics" }).click();

      // The native timer locks independently of the focused window and its store.
      await vault.lock();
      expect(shell.vault.getSnapshot().status?.unlocked).toBe(true);
      await page.getByRole("button", { name: action + " diagnostics" }).click();
      await expect.poll(() => shell.vault.getSnapshot().status?.unlocked).toBe(false);
      await expect.poll(report).toContain("Identities: Unknown");
      await expect.poll(() => writeText.mock.calls).toEqual(action === "Copy" ? [[report()]] : []);
    } finally {
      shell.dispose();
    }
  },
);

it("shows and copies only confirmed host and identity counts through failed reads and locks", async () => {
  const { hosts, vault, shell, writeText } = fixture();
  const check = async (hostLine: string, identityLine: string) => {
    await expect.poll(() => report().split("\n")).toContain(hostLine);
    await expect.poll(() => report().split("\n")).toContain(identityLine);
    const calls = writeText.mock.calls.length;
    await page.getByRole("button", { name: "Copy diagnostics" }).click();
    await expect.poll(() => writeText.mock.calls.length).toBe(calls + 1);
    expect(writeText).toHaveBeenLastCalledWith(report());
  };
  try {
    await shell.vault.create("test vault password");
    // The native vault has locked since this window last checked it.
    await vault.lock();
    let release!: () => void;
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    const status = vault.status.bind(vault);
    vi.spyOn(vault, "status").mockImplementationOnce(async () => {
      await pending;
      return status();
    });
    vi.spyOn(hosts, "list").mockRejectedValueOnce(new Error("Host list unavailable"));
    await shell.hosts.load();
    await render(<AboutDiagnostics shell={shell} />);
    await page.getByRole("button", { name: "View diagnostics" }).click();
    try {
      await check("Hosts: Unknown", "Identities: Unknown");
    } finally {
      release();
    }
    await expect.poll(() => shell.vault.getSnapshot().status?.unlocked).toBe(false);
    await shell.vault.unlock("test vault password");
    await check("Hosts: Unknown", "Identities: 0");
    await shell.hosts.load();
    await check("Hosts: 0 (0 SSH)", "Identities: 0");
    await shell.hosts.saveHost({ label: "Private host", address: "private.test", protocol: "ssh" });
    await shell.vault.saveIdentity({ name: "Private identity" });
    await check("Hosts: 1 (1 SSH)", "Identities: 1");
    vi.spyOn(hosts, "list").mockRejectedValueOnce(new Error("Reload failed"));
    await shell.hosts.load();
    await shell.vault.lock();
    await check("Hosts: Unknown", "Identities: Unknown");
    await shell.vault.unlock("test vault password");
    await check("Hosts: Unknown", "Identities: 1");
    const list = vault.identities.bind(vault);
    vi.spyOn(vault, "identities").mockImplementationOnce(async () => {
      await vault.lock();
      return list();
    });
    await shell.vault.refresh();
    await check("Hosts: Unknown", "Identities: Unknown");
    expect(shell.vault.getSnapshot().status?.unlocked).toBe(false);
  } finally {
    shell.dispose();
  }
});
