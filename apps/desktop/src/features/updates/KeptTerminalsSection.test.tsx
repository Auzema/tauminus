// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import "@/design/tokens.css";
import "@/design/primitives.css";
import type { KeptReleasesView, KeptRenewedView } from "@/ipc/sessions.ts";
import { KeptTerminalsSection } from "./KeptTerminalsSection.tsx";

const section = () => page.getByRole("region", { name: "Running terminals" });
const text = () => section().element().textContent ?? "";
const update = () => page.getByRole("button", { name: "Update terminals" });

const old: KeptReleasesView = {
  current: "0.0.7",
  kept: [
    { version: "0.0.6", terminals: 2, older: true },
    { version: "0.0.7", terminals: 1, older: false },
  ],
};
const fresh: KeptReleasesView = {
  current: "0.0.7",
  kept: [{ version: "0.0.7", terminals: 3, older: false }],
};

function client(views: KeptReleasesView[], renewed?: () => Promise<KeptRenewedView>) {
  const releases = vi.fn<(host: string | null) => Promise<KeptReleasesView>>(async () => {
    const [first, ...rest] = views;
    if (rest.length > 0) views.shift();
    return first!;
  });
  const renew = vi.fn<(host: string | null) => Promise<KeptRenewedView>>(() => renewed!());
  return { sessions: { keptReleases: releases, keptRenew: renew }, releases, renew };
}

describe("the terminals that go on without the app", () => {
  it("says nothing where none is kept", async () => {
    const { sessions, releases } = client([{ current: "0.0.7", kept: [] }]);
    await render(<KeptTerminalsSection client={sessions} host={null} />);
    await expect.poll(() => releases.mock.calls).toEqual([[null]]);
    expect(section().query()).toBeNull();
  });

  it("updates the older ones of its host on a click and shows what they run then", async () => {
    let finish!: (done: KeptRenewedView) => void;
    const { sessions, renew } = client([old, fresh], () => new Promise((ok) => (finish = ok)));
    await render(<KeptTerminalsSection client={sessions} host="h1" />);
    await expect.element(update()).toBeVisible();
    expect(text()).toContain("2 terminals");
    expect(text()).toContain("Helper 0.0.6, available 0.0.7");
    expect(text()).toContain("1 terminal");

    await update().click();
    await expect.element(page.getByRole("button", { name: "Updating…" })).toBeDisabled();
    expect(renew.mock.calls).toEqual([["h1"]]);
    finish({ updated: 2, failed: [] });
    await expect.poll(text).toContain("2 terminals updated.");
    expect(text()).toContain("3 terminals");
    expect(text()).not.toContain("0.0.6");
    expect(update().query()).toBeNull();
  });

  it("says which stay as they are and why, and offers it again", async () => {
    const { sessions } = client([old], async () => ({
      updated: 1,
      failed: ["the new version is not installed"],
    }));
    await render(<KeptTerminalsSection client={sessions} host={null} />);
    await update().click();
    await expect
      .poll(text)
      .toContain(
        "1 terminal updated. 1 terminal not updated and still running: the new version is not installed",
      );
    await expect.element(update()).toBeEnabled();
  });

  it("says why nothing could be updated", async () => {
    const { sessions } = client([old], async () => {
      throw new Error("Install the guard helper 0.0.7 on the host's page first.");
    });
    await render(<KeptTerminalsSection client={sessions} host="h1" />);
    await update().click();
    await expect.poll(() => page.getByRole("alert").query()?.textContent).toContain("Install the");
    await expect.element(update()).toBeEnabled();
  });
});
