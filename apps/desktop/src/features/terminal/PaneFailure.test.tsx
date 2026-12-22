// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import type { ErrorCode } from "@/ipc/index.ts";

import { PaneFailure } from "./PaneFailure.tsx";

describe("PaneFailure", () => {
  it("names the host key class and offers no way around it", async () => {
    const view = await render(
      <PaneFailure
        target="db"
        code="host_key_changed"
        message="known_hosts:3"
        onRetry={vi.fn<() => void>()}
      />,
    );
    const alert = view.getByRole("alert");
    await expect.element(alert).toHaveAttribute("data-class", "hostKey");
    await expect
      .element(alert.getByText("The host key does not match the one on record."))
      .toBeVisible();
    await expect.element(alert.getByRole("button", { name: "Try again" })).not.toBeInTheDocument();
  });

  it("names the network class and allows a retry", async () => {
    const onRetry = vi.fn<() => void>();
    const view = await render(
      <PaneFailure
        target="nobody.test"
        code="connect_failed"
        message="could not resolve nobody.test"
        onRetry={onRetry}
      />,
    );
    const alert = view.getByRole("alert");
    await expect.element(alert).toHaveAttribute("data-class", "networkOrDns");
    await expect
      .element(
        alert.getByText("The host name did not resolve or the network did not reach the host."),
      )
      .toBeVisible();
    await alert.getByRole("button", { name: "Try again" }).click();
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it("offers a retry when TCP dialing times out before SSH sign-in", async () => {
    const onRetry = vi.fn<() => void>();
    const view = await render(
      <PaneFailure
        target="target.example"
        code="connect_failed"
        errorClass="timeout"
        message="target.example:22 did not answer within 5 s"
        onRetry={onRetry}
      />,
    );
    const alert = view.getByRole("alert");
    await expect.element(alert).toHaveAttribute("data-class", "timeout");
    await expect
      .element(alert.getByRole("heading", { name: "Timed out connecting to target.example" }))
      .toBeVisible();
    await expect
      .element(
        alert.getByText("Check your network connection and the host address, then try again."),
      )
      .toBeVisible();
    await expect
      .element(alert.getByText("target.example:22 did not answer within 5 s"))
      .toBeVisible();
    await alert.getByRole("button", { name: "Try again" }).click();
    expect(onRetry).toHaveBeenCalledOnce();
  });

  it("names a refused jump host and points at the host's jump hosts", async () => {
    const view = await render(
      <PaneFailure
        target="db"
        code="connect_failed"
        errorClass="proxyOrJump"
        message="bastion refused the forward"
        onRetry={vi.fn<() => void>()}
      />,
    );
    const alert = view.getByRole("alert");
    await expect.element(alert).toHaveAttribute("data-class", "proxyOrJump");
    await expect
      .element(alert.getByRole("heading", { name: "Could not reach db through its jump host" }))
      .toBeVisible();
    await expect
      .element(alert.getByText("Check the jump hosts in this host's settings.", { exact: false }))
      .toBeVisible();
  });
});

async function show(code: ErrorCode) {
  const onRetry = vi.fn<() => void>();
  const view = await render(
    <PaneFailure target="web" code={code} message="the host said no" onRetry={onRetry} />,
  );
  return { view, onRetry };
}

describe("what a failed open offers", () => {
  it.each(["not_found", "connect_failed"] as const)(
    "offers only Try again for the ambiguous %s",
    async (code) => {
      const { view, onRetry } = await show(code);
      await expect.element(view.getByRole("button", { name: "Try again" })).toBeVisible();
      expect(view.getByRole("button").elements()).toHaveLength(1);
      await view.getByRole("button", { name: "Try again" }).click();
      expect(onRetry).toHaveBeenCalledOnce();
    },
  );

  it("shows an unconfirmed request without a retry, which would send it again", async () => {
    const { view } = await show("unconfirmed");
    await expect.element(view.getByRole("heading", { name: "Not confirmed on web" })).toBeVisible();
    expect(view.getByRole("button").elements()).toHaveLength(0);
  });
});
