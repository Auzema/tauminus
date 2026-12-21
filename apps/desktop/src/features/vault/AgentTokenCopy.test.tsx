// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { describe, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";

import { ToastProvider } from "@/design/Toast.tsx";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";
import type { AgentTokenReviewView } from "@/ipc/vault.ts";

import { AgentTokenCopy, othersText } from "./AgentTokenCopy.tsx";

const TOKEN = "sk-fixtureCopyToken";

async function rig(host: string | null) {
  const vault = fakeVault();
  await vault.create("fixture master");
  const record = await vault.saveIdentity({ name: "Codex key", password: TOKEN });
  await vault.saveIdentity({ name: "Synced key", password: "sk-other", sync: true });
  const unlock = vi.fn<() => void>();
  const screen = await render(
    <ToastProvider>
      <AgentTokenCopy
        client={vault}
        host={host}
        identities={await vault.identities()}
        unlocked
        unlock={unlock}
      />
    </ToastProvider>,
  );
  return { vault, record, unlock, screen };
}

async function review() {
  await page.getByRole("button", { name: "Vault record" }).click();
  await page.getByRole("option", { name: "Codex key" }).click();
  await page.getByRole("button", { name: "Review copy" }).click();
  return page.getByRole("dialog");
}

describe("AgentTokenCopy", () => {
  it("warns when the host has other accounts, and Cancel writes nothing", async () => {
    const { vault } = await rig("build");
    const cancel = vi.spyOn(vault, "cancelAgentToken");
    const copy = vi.spyOn(vault, "copyAgentToken");
    const dialog = await review();
    await expect
      .poll(() => dialog.query()?.textContent)
      .toContain("Copy the Codex token to build?");
    await expect.poll(() => dialog.query()?.textContent).toContain("~/.codex/auth.json");
    await expect
      .element(dialog.getByRole("alert"))
      .toHaveTextContent(
        "Warning: This host has 1 other account: alice. An administrator of the host can read the token.",
      );
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect.element(page.getByRole("dialog")).not.toBeInTheDocument();
    expect(cancel).toHaveBeenCalledOnce();
    expect(copy).not.toHaveBeenCalled();
    expect(vault.copiedTokens()).toEqual([]);
    await expect
      .element(page.getByText("Copy cancelled. Nothing was written."))
      .not.toBeInTheDocument();
    // The cancelled review cannot be copied later.
    const reviewId = cancel.mock.calls[0]![0];
    await expect(vault.copyAgentToken(reviewId, "build", "codex")).rejects.toThrow(
      "this review expired or was cancelled",
    );
    expect(vault.copiedTokens()).toEqual([]);
  });

  it("copies once after Copy token, and the view never holds the token", async () => {
    const { vault, record } = await rig(null);
    const dialog = await review();
    await expect
      .poll(() => dialog.query()?.textContent)
      .toContain("Tauminus found no other local accounts on this host.");
    expect(dialog.query()?.querySelector('[role="alert"]')).toBeNull();
    await dialog.getByRole("button", { name: "Copy token" }).click();
    await expect
      .element(page.getByText("Copied the token to ~/.codex/auth.json on This computer."))
      .toBeVisible();
    expect(vault.copiedTokens()).toEqual([`local codex ${record}`]);
    expect(document.body.textContent).not.toContain(TOKEN);
  });

  it("a no in the system dialog closes with nothing written", async () => {
    const { vault } = await rig("build");
    vi.spyOn(vault, "copyAgentToken").mockRejectedValue(
      new SessionCommandError({
        code: "cancelled",
        message: "The copy was cancelled. Nothing was written.",
      }),
    );
    const dialog = await review();
    await dialog.getByRole("button", { name: "Copy token" }).click();
    await expect.element(page.getByRole("dialog")).not.toBeInTheDocument();
    await expect
      .element(page.getByText("Copy cancelled. Nothing was written."))
      .not.toBeInTheDocument();
    expect(vault.copiedTokens()).toEqual([]);
  });

  it("does not offer a record shared through sync", async () => {
    await rig("build");
    await page.getByRole("button", { name: "Vault record" }).click();
    const synced = page.getByRole("option", { name: /Synced key/u });
    await expect.element(synced).toHaveAttribute("aria-disabled", "true");
  });

  it("asks for an unlock while the vault is locked", async () => {
    const unlock = vi.fn<() => void>();
    await render(
      <AgentTokenCopy
        client={fakeVault()}
        host="build"
        identities={[]}
        unlocked={false}
        unlock={unlock}
      />,
    );
    await page.getByRole("button", { name: "Unlock the vault" }).click();
    expect(unlock).toHaveBeenCalledOnce();
    expect(page.getByRole("button", { name: "Review copy" }).query()).toBeNull();
  });

  it("says when the host's accounts are unknown", () => {
    const view: AgentTokenReviewView = {
      review: "r",
      host: "build",
      hostLabel: "build",
      agent: "codex",
      agentName: "Codex",
      credentialRecordName: "Codex key",
      destination: "~/.codex/auth.json",
      otherUsers: { kind: "unknown" },
      shared: true,
    };
    expect(othersText(view)).toBe("Tauminus could not tell whether other people use this host.");
    expect(
      othersText({
        ...view,
        otherUsers: { kind: "known", count: 3, names: ["a", "b"], sessions: 0 },
      }),
    ).toBe(
      "This host has 3 other accounts: a, b and 1 more. An administrator of the host can read the token.",
    );
  });

  it("reports no other local accounts, and warns about other sessions of the account", () => {
    const view: AgentTokenReviewView = {
      review: "r",
      host: "build",
      hostLabel: "build",
      agent: "codex",
      agentName: "Codex",
      credentialRecordName: "Codex key",
      destination: "~/.codex/auth.json",
      otherUsers: { kind: "known", count: 0, names: [], sessions: 0 },
      shared: false,
    };
    expect(othersText(view)).toBe("Tauminus found no other local accounts on this host.");
    expect(
      othersText({
        ...view,
        otherUsers: { kind: "known", count: 0, names: [], sessions: 2 },
        shared: true,
      }),
    ).toBe(
      "Tauminus found no other local accounts on this host. Your account has 2 other login sessions on this host. Anyone using them can read the token.",
    );
  });
});
