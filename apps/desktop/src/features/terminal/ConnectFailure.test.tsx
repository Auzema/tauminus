// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import type { ErrorCode } from "@/ipc/index.ts";

import { ConnectFailure } from "./ConnectFailure.tsx";

async function show(code: ErrorCode) {
  const onRetry = vi.fn<() => void>();
  const onNewSession = vi.fn<() => void>();
  const onRescan = vi.fn<() => void>();
  const view = await render(
    <ConnectFailure
      target="web"
      code={code}
      message="the host said no"
      onRetry={onRetry}
      onNewSession={onNewSession}
      onRescan={onRescan}
    />,
  );
  return { view, onRetry, onNewSession, onRescan };
}

describe("what a failed Herdr attach says", () => {
  it.each(["session_gone", "session_changed", "check_failed"] as const)(
    "says the check may have started the core, for %s",
    async (code) => {
      const view = await render(
        <ConnectFailure
          target="web"
          code={code}
          message="the host said no"
          onRetry={() => undefined}
          onNewSession={() => undefined}
          herdr
        />,
      );
      await expect
        .element(view.getByText(/The Herdr command starts a stopped Herdr core/u))
        .toBeVisible();
      expect(view.getByText(/Nothing was attached or created/u).query()).toBeNull();
    },
  );

  it("names the session New session starts as a tmux one", async () => {
    const onNewSession = vi.fn<() => void>();
    const view = await render(
      <ConnectFailure
        target="web"
        code="session_changed"
        message="gone"
        onRetry={() => undefined}
        onNewSession={onNewSession}
        herdr
      />,
    );
    await view.getByRole("button", { name: "New tmux session" }).click();
    expect(onNewSession).toHaveBeenCalledOnce();
    expect(view.getByRole("button", { name: "New session" }).query()).toBeNull();
  });
});

describe("what a failed session attach offers", () => {
  it.each(["session_gone", "session_changed"] as const)(
    "offers New session, and no retry, for %s",
    async (code) => {
      const { view, onNewSession } = await show(code);
      await expect.element(view.getByRole("button", { name: "New session" })).toBeVisible();
      expect(view.getByRole("button", { name: "Try again" }).query()).toBeNull();
      await view.getByRole("button", { name: "New session" }).click();
      expect(onNewSession).toHaveBeenCalledOnce();
    },
  );

  it.each(["not_found", "connect_failed"] as const)(
    "offers only Try again for the ambiguous %s",
    async (code) => {
      const { view, onRetry } = await show(code);
      await expect.element(view.getByRole("button", { name: "Try again" })).toBeVisible();
      expect(view.getByRole("button", { name: "New session" }).query()).toBeNull();
      await view.getByRole("button", { name: "Try again" }).click();
      expect(onRetry).toHaveBeenCalledOnce();
    },
  );

  it("shows an unconfirmed request with a rescan action, and no retry or new session", async () => {
    const { view, onRescan, onRetry } = await show("unconfirmed");
    await expect.element(view.getByRole("button", { name: "Rescan sessions" })).toBeVisible();
    expect(view.getByRole("button", { name: "Try again" }).query()).toBeNull();
    expect(view.getByRole("button", { name: "New session" }).query()).toBeNull();
    await view.getByRole("button", { name: "Rescan sessions" }).click();
    expect(onRescan).toHaveBeenCalledOnce();
    expect(onRetry).not.toHaveBeenCalled();
  });
});
