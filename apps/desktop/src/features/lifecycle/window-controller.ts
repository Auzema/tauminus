// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { liveState } from "@/features/hosts/host-status.ts";
import { snapshotOf } from "@/features/hosts/host-axes.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import type { LifecycleStatus } from "@/ipc/index.ts";
import {
  effectiveCloseBehavior,
  effectiveMinimizeBehavior,
} from "@/features/settings-dialog/readers.ts";
import {
  type QuitImpact,
  type QuitTransfersState,
  computeQuitImpact,
} from "@/features/lifecycle/quit-impact.ts";
import type { WindowState, WorkbenchOptions } from "@/app/window-state.ts";
import type { Workbench } from "@/app/workbench.ts";

/** Tracks window lifecycle, confirmed runtimes and the effects of quitting. */
export class WindowLifecycle {
  get #state(): WindowState {
    return this.#app.getState();
  }

  readonly #app: Workbench;

  constructor(app: Workbench) {
    this.#app = app;
  }

  #stopLifecycle: (() => void) | undefined;

  #quitRefreshTimer: ReturnType<typeof setInterval> | undefined;

  #quitDialogEpoch = 0;

  #quitTransferInFlight = false;

  readonly #linkUnsubs = new Map<string, () => void>();

  #applyLifecycleStatus(status: LifecycleStatus): void {
    const closeBehavior = effectiveCloseBehavior(this.#app.settings.views, status.trayAvailable);
    const minimizeBehavior = effectiveMinimizeBehavior(
      this.#app.settings.views,
      status.trayAvailable,
    );
    this.#app.setState({
      ...this.#state,
      lifecycleStatus: status,
      windowMaximized: status.maximized,
      closeBehavior,
      minimizeBehavior,
    });
  }

  /** Updates tray availability without overwriting live window maximize state. */
  #applyTrayAvailability(trayAvailable: boolean, linuxTrayFallback: boolean): void {
    const closeBehavior = effectiveCloseBehavior(this.#app.settings.views, trayAvailable);
    const minimizeBehavior = effectiveMinimizeBehavior(this.#app.settings.views, trayAvailable);
    this.#app.setState({
      ...this.#state,
      lifecycleStatus: {
        ...this.#state.lifecycleStatus,
        trayAvailable,
        linuxTrayFallback,
        maximized: this.#state.windowMaximized,
      },
      closeBehavior,
      minimizeBehavior,
    });
  }

  syncWindowBehaviors(): void {
    const trayAvailable = this.#state.lifecycleStatus.trayAvailable;
    const closeBehavior = effectiveCloseBehavior(this.#app.settings.views, trayAvailable);
    const minimizeBehavior = effectiveMinimizeBehavior(this.#app.settings.views, trayAvailable);
    if (
      closeBehavior !== this.#state.closeBehavior ||
      minimizeBehavior !== this.#state.minimizeBehavior
    ) {
      this.#app.setState({ ...this.#state, closeBehavior, minimizeBehavior });
    }
  }

  #syncHostLinks(): void {
    const hosts = this.#app.hosts.getSnapshot().view.hosts;
    const activeIds = new Set(hosts.filter((h) => h.protocol === "ssh").map((h) => h.id));
    this.#app.inventory?.sync([...activeIds]);
    if (!this.#app.hostLinks) return;
    for (const [id, unsub] of this.#linkUnsubs) {
      if (!activeIds.has(id)) {
        unsub();
        this.#linkUnsubs.delete(id);
        if (this.#state.hostLinks.has(id)) {
          const next = new Map(this.#state.hostLinks);
          next.delete(id);
          this.#app.setState({ ...this.#state, hostLinks: next });
        }
      }
    }
    for (const id of activeIds) {
      if (this.#linkUnsubs.has(id)) continue;
      const unsub = this.#app.hostLinks.subscribe(
        id,
        (link) => {
          const next = new Map(this.#state.hostLinks);
          next.set(id, link);
          let lastConfirmedRuntimes = this.#state.lastConfirmedRuntimes;
          let lastLive = this.#state.lastLive;
          const snapshot = snapshotOf(link);
          if (snapshot) {
            const kept = new Map(lastLive);
            kept.set(id, snapshot);
            lastLive = kept;
          }
          const live = liveState(link);
          if (live && live.runtimes.length > 0) {
            const runtime = live.runtimes.includes("herdr")
              ? "herdr"
              : live.runtimes.includes("tmux")
                ? "tmux"
                : undefined;
            if (runtime) {
              const updated = new Map(lastConfirmedRuntimes);
              updated.set(id, { runtime, observedMs: live.atMs ?? Date.now() });
              lastConfirmedRuntimes = updated;
            }
          }
          this.#app.setState({ ...this.#state, hostLinks: next, lastConfirmedRuntimes, lastLive });
        },
        () => {},
      );
      this.#linkUnsubs.set(id, unsub);
    }
  }

  #impactWatchers = 0;

  #watchingImpact(): boolean {
    return this.#state.quitDialogOpen || this.#impactWatchers > 0;
  }

  #stopQuitRefresh(): void {
    this.#quitDialogEpoch += 1;
    this.#quitTransferInFlight = false;
    if (this.#quitRefreshTimer !== undefined) {
      clearInterval(this.#quitRefreshTimer);
      this.#quitRefreshTimer = undefined;
    }
  }

  #refreshQuitTransfers(): void {
    if (!this.#app.files || this.#quitTransferInFlight) return;
    const epoch = this.#quitDialogEpoch;
    this.#quitTransferInFlight = true;
    void this.#app.files
      .transfers()
      .then(
        (transfers) => {
          if (epoch !== this.#quitDialogEpoch || !this.#watchingImpact()) return;
          this.#app.setState({ ...this.#state, quitTransfers: { kind: "ready", transfers } });
        },
        (error: unknown) => {
          if (epoch !== this.#quitDialogEpoch || !this.#watchingImpact()) return;
          this.#app.setState({
            ...this.#state,
            quitTransfers: { kind: "error", message: messageOf(error) },
          });
        },
      )
      .finally(() => {
        if (epoch === this.#quitDialogEpoch) this.#quitTransferInFlight = false;
      });
  }

  /**
   * Keeps live host links, port forwards, and SFTP transfers refreshed while an
   * impact view (such as the app-update restart confirmation) is visible.
   */
  watchQuitImpact(): () => void {
    this.#impactWatchers += 1;
    if (this.#impactWatchers === 1 && !this.#state.quitDialogOpen) {
      this.#stopQuitRefresh();
      const quitTransfers: QuitTransfersState = this.#app.files
        ? { kind: "loading" }
        : { kind: "ready", transfers: [] };
      this.#app.setState({ ...this.#state, quitTransfers });
      this.#syncHostLinks();
      void this.#app.forwards?.refresh();
      this.#refreshQuitTransfers();
      if (this.#app.files || this.#app.forwards) {
        this.#quitRefreshTimer = setInterval(() => {
          if (!this.#watchingImpact()) {
            this.#stopQuitRefresh();
            return;
          }
          void this.#app.forwards?.refresh();
          this.#refreshQuitTransfers();
        }, 1000);
      }
    }
    let stopped = false;
    return () => {
      if (stopped) return;
      stopped = true;
      this.#impactWatchers = Math.max(0, this.#impactWatchers - 1);
      if (!this.#watchingImpact()) {
        this.#stopQuitRefresh();
        this.#app.setState({ ...this.#state, quitTransfers: { kind: "ready", transfers: [] } });
      }
    };
  }

  /**
   * Requests Quit through the native lifecycle cancellation path (same as tray
   * Quit) so any pending Close probe is invalidated before opening the Quit
   * confirmation dialog.
   */
  requestQuit(): void {
    if (this.#app.lifecycle) {
      void this.#app.lifecycle.requestQuit().catch(() => {
        this.openQuitDialog();
      });
      return;
    }
    this.openQuitDialog();
  }

  /** Opens the Quit impact confirmation dialog and refreshes active forwards and transfers. */
  openQuitDialog(): void {
    this.#stopQuitRefresh();
    const quitTransfers: QuitTransfersState = this.#app.files
      ? { kind: "loading" }
      : { kind: "ready", transfers: [] };
    this.#app.setState({ ...this.#state, quitDialogOpen: true, quitTransfers });
    this.#syncHostLinks();
    void this.#app.forwards?.refresh();
    this.#refreshQuitTransfers();
    if (this.#app.files || this.#app.forwards) {
      this.#quitRefreshTimer = setInterval(() => {
        if (!this.#state.quitDialogOpen) {
          this.#stopQuitRefresh();
          return;
        }
        void this.#app.forwards?.refresh();
        this.#refreshQuitTransfers();
      }, 1000);
    }
  }

  closeQuitDialog(): void {
    if (!this.#state.quitDialogOpen) return;
    this.#stopQuitRefresh();
    this.#app.setState({
      ...this.#state,
      quitDialogOpen: false,
      quitTransfers: { kind: "ready", transfers: [] },
    });
    this.#app.focusActivePane();
  }

  confirmQuit(): void {
    this.#stopQuitRefresh();
    this.#app.setState({
      ...this.#state,
      quitDialogOpen: false,
      quitTransfers: { kind: "ready", transfers: [] },
    });
    void this.#app.lifecycle?.confirmQuit().catch((error: unknown) => {
      console.warn("quit confirm failed", error);
    });
  }

  minimizeWindow(): void {
    void this.#app.lifecycle?.minimize().catch((error: unknown) => {
      console.warn("window minimize failed", error);
    });
  }

  toggleWindowMaximize(): void {
    if (!this.#app.lifecycle) return;
    void this.#app.lifecycle.toggleMaximize().then(
      (windowMaximized) =>
        this.#app.setState({
          ...this.#state,
          windowMaximized,
          lifecycleStatus: {
            ...this.#state.lifecycleStatus,
            maximized: windowMaximized,
          },
        }),
      (error: unknown) => console.warn("window maximize failed", error),
    );
  }

  requestCloseWindow(): void {
    if (this.#app.lifecycle) {
      void this.#app.lifecycle.requestClose().catch((error: unknown) => {
        console.warn("window close request failed", error);
      });
      return;
    }
    if (this.#state.closeBehavior === "quit") {
      this.openQuitDialog();
    }
  }

  /** Computes the current Quit impact summary for the Quit dialog. */
  quitImpact(formatTime?: (ms: number) => string): QuitImpact {
    let activeForwards = 0;
    if (this.#app.forwards) {
      for (const forward of this.#app.forwards.getSnapshot().running.values()) {
        if (forward.port !== null) activeForwards += 1;
      }
    }
    return computeQuitImpact({
      tabs: this.#app.workspace.getSnapshot().tabs,
      retained: this.#app.workspace.getRetainedTerminals(),
      specOf: (paneId) => this.#app.workspace.terminal(paneId)?.spec,
      hosts: this.#app.hosts.getSnapshot().view.hosts,
      links: this.#state.hostLinks,
      inventory: this.#app.inventory?.getSnapshot() ?? new Map(),
      lastConfirmed: this.#state.lastConfirmedRuntimes,
      activeForwards,
      transfers: this.#state.quitTransfers,
      ...(formatTime ? { formatTime } : {}),
    });
  }

  watchLifecycle(options: WorkbenchOptions): void {
    if (options.lifecycle) {
      this.#stopLifecycle = options.lifecycle.watch((event) => {
        if (event.kind === "agentNoticeOpened") {
          this.#app.agentActivity.queueNotification(event.key);
        } else if (event.kind === "quitRequested") {
          this.openQuitDialog();
        } else if (event.kind === "maximizedChanged") {
          if (this.#state.windowMaximized !== event.maximized) {
            this.#app.setState({
              ...this.#state,
              windowMaximized: event.maximized,
              lifecycleStatus: {
                ...this.#state.lifecycleStatus,
                maximized: event.maximized,
              },
            });
          }
        } else if (event.kind === "trayAvailabilityChanged") {
          this.#applyTrayAvailability(event.trayAvailable, event.linuxTrayFallback);
        }
      });
      void options.lifecycle.status().then(
        (status) => this.#applyLifecycleStatus(status),
        (error: unknown) => console.warn("lifecycle status failed", error),
      );
    }
    this.#syncHostLinks();
    this.#app.hosts.subscribe(() => {
      this.#syncHostLinks();
    });
  }

  dispose(): void {
    this.#stopQuitRefresh();
    this.#stopLifecycle?.();
    for (const unsub of this.#linkUnsubs.values()) unsub();
    this.#linkUnsubs.clear();
  }
}
