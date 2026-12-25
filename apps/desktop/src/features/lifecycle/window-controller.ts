// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { layerOpen } from "@/design/focus.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import type { LifecycleStatus } from "@/ipc/index.ts";
import {
  effectiveCloseBehavior,
  effectiveMinimizeBehavior,
} from "@/features/settings-dialog/readers.ts";
import { specAgent } from "@/features/agents/pane-agent.ts";
import {
  type DetachedTerminal,
  type KeptTerminal,
  type QuitImpact,
  type QuitTransfersState,
  computeQuitImpact,
} from "@/features/lifecycle/quit-impact.ts";
import type { Tab } from "@/features/workspace/workspace.ts";
import type { WindowState, WorkbenchOptions } from "@/app/window-state.ts";
import type { Workbench } from "@/app/workbench.ts";

/** Tracks window lifecycle, host links and the effects of quitting. */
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
          this.#app.setState({ ...this.#state, hostLinks: next });
        },
        () => {},
      );
      this.#linkUnsubs.set(id, unsub);
    }
  }

  #impactWatchers = 0;

  get watchingImpact(): boolean {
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

  #startQuitRefresh(quitDialogOpen: boolean): void {
    this.#stopQuitRefresh();
    const quitTransfers: QuitTransfersState = this.#app.files
      ? { kind: "loading" }
      : { kind: "ready", transfers: [] };
    this.#app.setState({ ...this.#state, quitDialogOpen, quitTransfers });
    this.#syncHostLinks();
    const refresh = () => {
      void this.#app.forwards?.refresh();
      this.#refreshQuitTransfers();
    };
    refresh();
    if (this.#app.files || this.#app.forwards) {
      this.#quitRefreshTimer = setInterval(refresh, 1000);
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
          if (epoch !== this.#quitDialogEpoch || !this.watchingImpact) return;
          this.#app.setState({ ...this.#state, quitTransfers: { kind: "ready", transfers } });
        },
        (error: unknown) => {
          if (epoch !== this.#quitDialogEpoch || !this.watchingImpact) return;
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
      this.#startQuitRefresh(false);
    }
    let stopped = false;
    return () => {
      if (stopped) return;
      stopped = true;
      this.#impactWatchers = Math.max(0, this.#impactWatchers - 1);
      if (!this.watchingImpact) {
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
    this.#startQuitRefresh(true);
  }

  #dismissQuitDialog(): void {
    if (this.#impactWatchers > 0) {
      this.#app.setState({ ...this.#state, quitDialogOpen: false });
    } else {
      this.#stopQuitRefresh();
      this.#app.setState({
        ...this.#state,
        quitDialogOpen: false,
        quitTransfers: { kind: "ready", transfers: [] },
      });
    }
  }

  closeQuitDialog(): void {
    if (!this.#state.quitDialogOpen) return;
    this.#dismissQuitDialog();
    requestAnimationFrame(() => {
      if (!layerOpen()) this.#app.focusShownPane();
    });
  }

  /** Also ends `kept`, terminals that go on without the app: those the question named. */
  confirmQuit(kept: readonly KeptTerminal[] = []): void {
    this.#dismissQuitDialog();
    const end = kept.flatMap(({ session }) => session ?? []);
    void this.#app.lifecycle?.confirmQuit(end).catch((error: unknown) => {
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

  /** Whether nobody can say yet what runs for a pane. */
  unknownOf(paneId: string): boolean {
    const terminal = this.#app.workspace.terminal(paneId);
    return terminal?.mayStillRun === true || terminal?.seeking === true;
  }

  /** How the terminal in a pane goes on without the app, if it does. */
  keptOf(paneId: string, tab: Tab, detached?: DetachedTerminal): KeptTerminal | undefined {
    const terminal = detached ?? this.#app.workspace.terminal(paneId);
    if (!terminal?.outlivesApp) return undefined;
    return {
      paneId,
      session: terminal.sessionId,
      title: tab.name ?? (terminal.title || terminal.defaultTitle || "Terminal"),
      fullAccess: specAgent(this.#app, terminal.spec)?.launchMode === "yolo",
    };
  }

  /**
   * The current Quit impact without the editor's unsaved files, which this
   * controller cannot see. The Quit dialog and the restart confirmation use
   * the impact `Root` computes, which adds them.
   */
  quitImpact(): QuitImpact {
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
      unknownOf: (paneId) => this.unknownOf(paneId),
      keptOf: (paneId, tab, detached) => this.keptOf(paneId, tab, detached),
      hosts: this.#app.hosts.getSnapshot().view.hosts,
      activeForwards,
      transfers: this.#state.quitTransfers,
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
