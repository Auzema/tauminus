// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import type { ErrorCode } from "@/ipc/index.ts";

import { ConnectFailure } from "./ConnectFailure.tsx";

async function show(code: ErrorCode) {
  const onRetry = vi.fn<() => void>();
  const onNewSession = vi.fn<() => void>();
  const view = await render(
    <ConnectFailure
      target="web"
      code={code}
      message="the host said no"
      onRetry={onRetry}
      onNewSession={onNewSession}
    />,
  );
  return { view, onRetry, onNewSession };
}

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
});
