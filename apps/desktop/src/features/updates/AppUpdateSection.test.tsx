// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import type { QuitImpact } from "@/features/lifecycle/quit-impact.ts";
import { SessionCommandError, type UpdateView } from "@/ipc/index.ts";

import { AppUpdateSection } from "./AppUpdateSection.tsx";
import { UpdateStatusMark } from "./UpdateStatusMark.tsx";
import { UpdatesStore } from "./updates-store.ts";

const RELEASE: UpdateView = {
  version: "0.15.0",
  current: "0.14.0",
  date: null,
  notes: "Faster sync.\nFewer bugs.",
};

describe("AppUpdateSection", () => {
  it("loads the running app version and shows it for Installed and Latest when up to date", async () => {
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "1.2.3",
          ready: null,
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => ({ current: "1.2.3", update: null }),
        install: async () => {},
        postpone: async () => {},
        restart: async () => {},
      },
      undefined,
    );

    const screen = await render(<AppUpdateSection store={store} />);
    await expect.element(screen.getByText("Tauminus 1.2.3")).toBeVisible();
    await expect.element(screen.getByText("Not checked this session")).toBeVisible();

    await screen.getByRole("button", { name: "Check for updates" }).click();
    await expect.element(screen.getByText("Up to date.")).toBeVisible();
    // Both Installed and Latest show the running version, never 0.0.0.
    const matches = screen.getByText("Tauminus 1.2.3").elements();
    expect(matches.length).toBe(2);
  });

  it("stops at Ready to restart after download and never restarts on its own", async () => {
    const restarted = vi.fn<() => Promise<void>>(async () => {});
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.14.0",
          ready: null,
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => ({ current: "0.14.0", update: RELEASE }),
        install: async (progress) => {
          progress(50);
          progress(100);
        },
        postpone: async () => {},
        restart: restarted,
      },
      undefined,
      Date.now,
      "0.14.0",
    );
    await store.check(true);

    const screen = await render(<AppUpdateSection store={store} />);
    await expect.element(screen.getByText("Tauminus 0.14.0")).toBeVisible();
    await expect.element(screen.getByText("Tauminus 0.15.0")).toBeVisible();
    await expect.element(screen.getByText("Release notes for 0.15.0")).toBeVisible();

    await screen.getByRole("button", { name: "Download 0.15.0" }).click();

    await expect.element(screen.getByText("Ready to restart.")).toBeVisible();
    expect(restarted).not.toHaveBeenCalled();
  });

  it("shows live counts, names plain SSH per host, and scopes the stop statement before remote states", async () => {
    const restarted = vi.fn<() => Promise<void>>(async () => {});
    const watched = vi.fn<() => () => void>(() => () => {});
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.14.0",
          ready: null,
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => ({ current: "0.14.0", update: RELEASE }),
        install: async (progress) => progress(100),
        postpone: async () => {},
        restart: restarted,
      },
      undefined,
      Date.now,
      "0.14.0",
    );
    await store.check(true);
    await store.download();

    const impact: QuitImpact = {
      localTabs: 2,
      activeForwards: 1,
      activeTransfers: 3,
      transfersStatus: { kind: "ready" },
      plainSshByHost: [
        { hostId: "h1", hostName: "staging-web", count: 2 },
        { hostId: "h2", hostName: "legacy-db", count: 1 },
      ],
      keeping: [{ hostId: "h3", hostName: "dev-box", runtime: "tmux" }],
      unknown: [
        {
          hostId: "h4",
          hostName: "prod-eu",
          runtime: "herdr",
          text: "last seen 14:32, state unknown until reconnect",
        },
      ],
    };

    const screen = await render(
      <AppUpdateSection store={store} impact={impact} onWatchImpact={watched} />,
    );
    await screen.getByRole("button", { name: "Restart…" }).click();

    expect(watched).toHaveBeenCalledTimes(1);
    const group = screen.getByRole("group", { name: "Restart impact" });
    await expect.element(group).toBeVisible();
    await expect.element(group.getByText("2 local terminal and agent tabs stop")).toBeVisible();
    await expect
      .element(group.getByText("3 running SFTP transfers stop and can be resumed"))
      .toBeVisible();
    await expect.element(group.getByText("1 active port forward stop until restart")).toBeVisible();
    await expect.element(group.getByText(/2 plain SSH sessions on staging-web end/)).toBeVisible();
    await expect.element(group.getByText(/1 plain SSH session on legacy-db end/)).toBeVisible();
    await expect
      .element(
        group.getByText(
          "Everything listed above stops on this computer; tmux and Herdr sessions on remote hosts are not stopped by this restart.",
        ),
      )
      .toBeVisible();
    await expect.element(group.getByText("On remote hosts:")).toBeVisible();
    await expect
      .element(group.getByText("dev-box: tmux session keeps running on the host"))
      .toBeVisible();
    await expect
      .element(group.getByText("prod-eu: last seen 14:32, state unknown until reconnect"))
      .toBeVisible();

    // The local-stop disclaimer appears before the remote hosts list so it never contradicts remote rows.
    const text = group.element().textContent ?? "";
    expect(text.indexOf("Everything listed above stops on this computer")).toBeLessThan(
      text.indexOf("On remote hosts:"),
    );

    expect(restarted).not.toHaveBeenCalled();
    await screen.getByRole("button", { name: "Restart now" }).click();
    expect(restarted).toHaveBeenCalledTimes(1);
  });

  it("postpones restart with Later, keeps the update for next start, and says so", async () => {
    const restarted = vi.fn<() => Promise<void>>(async () => {});
    const notified: string[] = [];
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.14.0",
          ready: null,
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => ({ current: "0.14.0", update: RELEASE }),
        install: async (progress) => progress(100),
        postpone: async () => {},
        restart: restarted,
      },
      undefined,
      Date.now,
      "0.14.0",
    );
    await store.check(true);
    await store.download();

    const screen = await render(
      <AppUpdateSection store={store} notify={(text) => notified.push(text)} />,
    );
    await screen.getByRole("button", { name: "Later" }).click();

    expect(restarted).not.toHaveBeenCalled();
    await expect.element(screen.getByText("Ready to restart, postponed.")).toBeVisible();
    await expect
      .element(
        screen.getByText("Tauminus 0.15.0 will be used on next start. Nothing restarts now."),
      )
      .toBeVisible();
    expect(notified).toEqual(["Tauminus 0.15.0 installs on next restart. Nothing restarts now."]);
  });

  it("shows Offline and Failed as distinct states, each with Retry", async () => {
    let mode: "offline" | "failed" | "ok" = "offline";
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.14.0",
          ready: null,
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => {
          if (mode === "offline") {
            throw new SessionCommandError({
              code: "connect_failed",
              message: "Could not reach github.com",
            });
          }
          if (mode === "failed") {
            throw new SessionCommandError({
              code: "protocol_error",
              message: "the request to the update server failed",
            });
          }
          return { current: "0.14.0", update: null };
        },
        install: async () => {},
        postpone: async () => {},
        restart: async () => {},
      },
      undefined,
      Date.now,
      "0.14.0",
    );

    const screen = await render(<AppUpdateSection store={store} />);
    await screen.getByRole("button", { name: "Check for updates" }).click();
    await expect
      .element(screen.getByText("Offline: could not reach the update server."))
      .toBeVisible();

    mode = "failed";
    await screen.getByRole("button", { name: "Retry" }).click();
    await expect
      .element(
        screen.getByText("Could not check for updates: the request to the update server failed."),
      )
      .toBeVisible();

    mode = "ok";
    await screen.getByRole("button", { name: "Retry" }).click();
    await expect.element(screen.getByText("Up to date.")).toBeVisible();
  });

  it("shows Offline on download connection failure and retries Download without re-checking", async () => {
    let checks = 0;
    let downloads = 0;
    let failOffline = true;
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.14.0",
          ready: null,
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => {
          checks += 1;
          return { current: "0.14.0", update: RELEASE };
        },
        install: async (progress) => {
          downloads += 1;
          if (failOffline) {
            throw new SessionCommandError({
              code: "connect_failed",
              message: "the download stopped: no data for 60 s",
            });
          }
          progress(100);
        },
        postpone: async () => {},
        restart: async () => {},
      },
      undefined,
      Date.now,
      "0.14.0",
    );
    await store.check(true);

    const screen = await render(<AppUpdateSection store={store} />);
    await screen.getByRole("button", { name: "Download 0.15.0" }).click();
    await expect
      .element(screen.getByText("Offline: could not reach the update server."))
      .toBeVisible();

    failOffline = false;
    await screen.getByRole("button", { name: "Retry" }).click();
    await expect.element(screen.getByText("Ready to restart.")).toBeVisible();
    expect(checks).toBe(1);
    expect(downloads).toBe(2);
  });

  it("has no control that updates the app and a host together", async () => {
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.14.0",
          ready: null,
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => ({ current: "0.14.0", update: RELEASE }),
        install: async () => {},
        postpone: async () => {},
        restart: async () => {},
      },
      undefined,
      Date.now,
      "0.14.0",
    );
    await store.check(true);

    const screen = await render(<AppUpdateSection store={store} />);
    await expect
      .element(screen.getByRole("button", { name: /update all/i }))
      .not.toBeInTheDocument();
  });
});

describe("UpdateStatusMark", () => {
  it("stays hidden when up to date and opens Updates when available or ready", async () => {
    const onOpen = vi.fn<() => void>();
    const store = new UpdatesStore(
      {
        version: async () => ({
          current: "0.14.0",
          ready: null,
          startupError: null,
          startupUnresolved: false,
        }),
        check: async () => ({ current: "0.14.0", update: RELEASE }),
        install: async (progress) => progress(100),
        postpone: async () => {},
        restart: async () => {},
      },
      undefined,
      Date.now,
      "0.14.0",
    );

    const screen = await render(<UpdateStatusMark store={store} onOpenUpdates={onOpen} />);
    await expect.element(screen.getByTestId("update-status-mark")).not.toBeInTheDocument();

    await store.check(false);
    const mark = screen.getByTestId("update-status-mark");
    await expect.element(mark).toHaveTextContent("Update 0.15.0 available");
    await mark.click();
    expect(onOpen).toHaveBeenCalledTimes(1);

    await store.download();
    await expect.element(mark).toHaveTextContent("Update 0.15.0 ready to restart");
  });
});
