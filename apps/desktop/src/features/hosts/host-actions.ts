// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { connectionOf, linkReason } from "@/features/hosts/host-status.ts";
import { environmentSummary } from "@/app/preflight-summary.ts";
import { type PaneId, paneIds } from "@/features/workspace/layout.ts";
import { HOME_PROJECT, type Tab } from "@/features/workspace/workspace.ts";
import type { HostSessions } from "@/features/hosts/host-axes.ts";
import type { AddHostMode } from "@/features/hosts/add-host.ts";
import { type HostImpact, computeHostImpact } from "@/features/hosts/host-impact.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { describeRule } from "@/features/forwards/rules.ts";
import type { ConnectionView, HostView, LocalShellView } from "@/ipc/index.ts";
import type { QuitTransfersState } from "@/features/lifecycle/quit-impact.ts";
import type { WindowState } from "@/app/window-state.ts";
import {
  type PaneProtocol,
  paneOf,
  savedHostId,
  sessionHost,
} from "@/features/workspace/session-place.ts";
import type { Workbench } from "@/app/workbench.ts";
import { layerOpen } from "@/design/focus.ts";

/** Opens host tools, reviews and host session actions. */
export class HostActions {
  get #state(): WindowState {
    return this.#app.getState();
  }

  readonly #app: Workbench;

  constructor(app: Workbench) {
    this.#app = app;
  }

  /** The last `hostSessions` answer per host and protocol, returned again while the counts hold. O(H). */
  readonly #sessionsSeen = new Map<string, HostSessions>();

  /** A connect waiting for the user to review a synced host. */
  #afterReview: { retry: () => void; host: string | undefined } | undefined;

  /** A connect waiting for the vault to unlock. */
  #afterUnlock: (() => void) | undefined;

  /** Shows the hosts other devices changed, then runs `retry` once the
   * user accepts `host`, or any host when it is not known. */
  reviewSyncThen(retry: () => void, host?: string): void {
    this.#afterReview = { retry, host };
    this.#app.settings.open({ group: "security" });
  }

  /** The sync dialog accepted `hosts`: run what waited for one of them. */
  syncReviewed(hosts: readonly string[]): void {
    const after = this.#afterReview;
    if (!after || hosts.length === 0) return;
    if (after.host !== undefined && !hosts.includes(after.host)) return;
    this.#afterReview = undefined;
    this.#app.settings.controller.close();
    after.retry();
  }

  /** Opens the files of a saved host, closing any others first. */
  openFiles(host: HostView): void {
    if (!this.#app.files) return;
    this.openHostTools(host.id, false, "SFTP");
  }

  /** Starts or stops a saved rule, with the forwarding list open to show it. */
  toggleForward(hostId: string, ruleId: string): void {
    if (!this.#app.forwards) return;
    this.openHostTools(hostId, false, "Tunnels");
    void this.#app.forwards.toggle(hostId, ruleId);
  }

  /** The saved host the focused pane opened over SSH or Mosh, if any. */
  focusedHost(): HostView | undefined {
    const spec = this.#app.workspace.focusedSpec();
    return spec?.kind === "host" || spec?.kind === "mosh"
      ? this.#app.hosts.getSnapshot().view.hosts.find((h) => h.id === spec.hostId)
      : undefined;
  }

  /** The focused pane types its host's password, after an unlock if need be. */
  fillPassword(): void {
    const controller = this.#app.activeController();
    if (!controller) return;
    void controller.fillPassword().then((outcome) => {
      if (outcome === "locked") this.unlockVaultThen(() => void controller.fillPassword());
    });
  }

  openTerminalTools(tab: "History" | "Session logs", host = this.focusedHost()?.id ?? null): void {
    this.openHostTools(host, false, "Terminal tools");
    const tools = this.#state.hostTools;
    if (tools?.section === "Terminal tools" && tools.host === host) {
      this.#app.setState({ ...this.#state, hostTools: { ...tools, terminalTab: tab } });
    }
  }

  /** Opens the vault, then runs `retry` once it is unlocked. Retries at
   * once when the vault is already open, for example from another pane. */
  unlockVaultThen(retry: () => void): void {
    void this.#app.vault.retryOrAsk(retry, () => {
      this.#afterUnlock = retry;
      this.openVault();
    });
  }

  /** Run the action that was waiting for the vault to unlock. */
  vaultUnlocked(): void {
    const retry = this.#afterUnlock;
    if (!retry) return;
    this.closeHostTools();
    retry();
  }

  /**
   * What the open panes of saved host `hostId` over `protocol` observe of
   * its connection. A pane opened over another protocol, before the host's
   * protocol changed, is not one of them:
   * how many run, how many are opening, whether one lost its connection,
   * whether one failed to connect, and how many failed panes a retry can
   * open again. The same counts return the same object, so a view can read
   * it as a store snapshot. O(T) for T terminals.
   */
  hostSessions(hostId: string, protocol: PaneProtocol): HostSessions {
    let live = 0;
    let opening = 0;
    let lost = false;
    let failed = false;
    let retryable = 0;
    this.#app.workspace.forEachTerminal((terminal) => {
      if (!paneOf(terminal.spec, hostId, protocol)) return;
      const status = terminal.getStatus();
      if (status.kind === "failed") retryable += 1;
      if (status.kind === "running") live += 1;
      else if (status.kind === "starting") opening += 1;
      else if (
        status.kind === "cached" ||
        (status.kind === "exited" && status.lost) ||
        (status.kind === "failed" && status.afterLoss)
      ) {
        lost = true;
      } else if (status.kind === "failed") {
        failed = true;
      }
    });
    const key = `${protocol}\n${hostId}`;
    const seen = this.#sessionsSeen.get(key);
    if (
      seen?.live === live &&
      seen.opening === opening &&
      seen.lost === lost &&
      seen.failed === failed &&
      seen.retryable === retryable
    ) {
      return seen;
    }
    const next = { live, opening, lost, failed, retryable };
    this.#sessionsSeen.set(key, next);
    return next;
  }

  /**
   * Opens again every pane of saved host `hostId` over `protocol` whose
   * session failed or lost its connection, through that pane's own open. A pane after
   * a loss keeps its screen. Running, opening and ended panes are left as
   * they are, and the keyboard stays where it is. Returns how many it
   * started. O(T) for T terminals.
   */
  retryFailedPanes(hostId: string, protocol: PaneProtocol): number {
    let started = 0;
    this.#app.workspace.forEachTerminal((terminal) => {
      if (!paneOf(terminal.spec, hostId, protocol)) return;
      if (terminal.getStatus().kind !== "failed") return;
      terminal.retry({ focus: false });
      if (terminal.getStatus().kind === "starting") started += 1;
    });
    return started;
  }

  /**
   * Calls `listener` when a pane of `hostId` over `protocol` changes status
   * or the panes change. The panes watched follow the workspace. O(T) per
   * workspace change.
   */
  watchHostSessions(hostId: string, protocol: PaneProtocol, listener: () => void): () => void {
    let panes: (() => void)[] = [];
    const watchPanes = () => {
      for (const stop of panes) stop();
      panes = [];
      this.#app.workspace.forEachTerminal((terminal) => {
        if (paneOf(terminal.spec, hostId, protocol)) panes.push(terminal.subscribe(listener));
      });
    };
    watchPanes();
    const stopWorkspace = this.#app.workspace.subscribe(() => {
      watchPanes();
      listener();
    });
    return () => {
      stopWorkspace();
      for (const stop of panes) stop();
    };
  }

  /**
   * Why a saved host is not connected. The host link decides when a pane
   * watches it; otherwise a live pane outweighs a failed one, and an
   * ordinary exit gives no connection evidence.
   */
  disconnectedReason(hostId: string): string | undefined {
    let link: ConnectionView | undefined;
    this.#app.workspace.forEachTerminal((terminal) => {
      if (savedHostId(terminal.spec) === hostId) link ??= connectionOf(terminal.hostLink);
    });
    if (link) return linkReason(link);
    let connected = false;
    let reason: string | undefined;
    this.#app.workspace.forEachTerminal((terminal) => {
      if (savedHostId(terminal.spec) !== hostId) return;
      const status = terminal.getStatus();
      if (status.kind === "running") connected = true;
      if (status.kind === "cached") {
        const connection = connectionOf(status.link);
        if (connection?.kind === "connected") {
          connected = true;
        } else if (connection?.kind === "connecting" || connection?.kind === "reconnecting") {
          reason = "disconnected, reconnecting";
        } else {
          reason ??=
            connection?.kind === "disabled" ? "the host is disabled" : "the connection was lost";
        }
      }
      if (status.kind === "exited" && status.lost) reason ??= "the connection was lost";
      if (
        status.kind === "failed" &&
        (status.afterLoss ||
          status.code === "connect_failed" ||
          status.code === "auth_failed" ||
          status.code === "host_key_changed" ||
          status.code === "host_key_revoked")
      ) {
        reason ??= status.message;
      }
    });
    return connected ? undefined : reason;
  }

  /**
   * The shells a new terminal on This computer may start, the default
   * first (spec 7.2-R2). Read whenever the launcher opens, so preflight
   * refreshes and default changes are visible immediately. Empty
   * when they cannot be read: the default shell still opens.
   */
  localShells(): Promise<LocalShellView[]> {
    return (this.#app.tabs.sessionClient.localShells?.() ?? Promise.resolve([])).catch(() => []);
  }

  /** Checks only after this explicit Host tools action. Cached reads never run probes. */
  async checkEnvironment(host: string | null, label: string): Promise<void> {
    if (!this.#app.preflight) return;
    try {
      const inventory = await this.#app.preflight.run(host);
      this.#app.hosts.notify(environmentSummary(label, inventory.probes));
    } catch (error) {
      this.#app.hosts.notify(`${label}: Check failed: ${messageOf(error)}`);
    }
  }

  /** Opens Settings on the Terminal group, scoped to a saved host; App for This computer. */
  openHostSettings(hostId: string | null): void {
    this.#app.settings.open({ group: "terminal", ...(hostId === null ? {} : { host: hostId }) });
  }

  /**
   * Add host from where the tree is not shown: the tree shows, in the
   * sheet of a narrow window, and its dialog opens in `mode`.
   */
  addHost(mode: AddHostMode = "create"): void {
    if (this.#state.addingHost) return;
    this.#app.setState({
      ...this.#state,
      addingHost: true,
      addHostMode: mode,
      navSheet: this.#state.frameMode === "narrow" || this.#state.navSheet,
    });
  }

  openTransferQueue(): void {
    this.#app.settings.controller.close();
    this.#app.setState({
      ...this.#state,
      hostTools: { host: null, edit: false, section: "SFTP", queueExpanded: true },
    });
  }

  openHostTools(
    id: string | null,
    edit = false,
    section?: "SFTP" | "Tunnels" | "Terminal tools",
    tunnelProject?: string,
  ): void {
    if (id !== null && !this.#app.hosts.getSnapshot().view.hosts.some((host) => host.id === id))
      return;
    this.#app.settings.controller.close();
    this.#app.setState({
      ...this.#state,
      hostTools: {
        host: id,
        edit,
        ...(section && { section }),
        ...(tunnelProject && { tunnelProject }),
      },
    });
  }

  /**
   * Opens Host tools at the form of group `id`, or of a new group when `id`
   * is null, with `host` as the target. A group with no host is reached here.
   */
  editGroupInHostTools(id: string | null, host: string | null = null): void {
    const { view } = this.#app.hosts.getSnapshot();
    if (id !== null && !view.groups.some((group) => group.id === id)) return;
    if (host !== null && !view.hosts.some((item) => item.id === host)) return;
    this.#app.settings.controller.close();
    this.#app.setState({ ...this.#state, hostTools: { host, edit: false, group: id } });
  }

  openVault(vaultTab: "Identities" | "Known hosts" = "Identities"): void {
    this.#app.settings.controller.close();
    this.#app.setState({
      ...this.#state,
      hostTools: {
        host: this.#state.hostTools?.host ?? null,
        edit: false,
        section: "Keys & vaults",
        vaultTab,
      },
    });
  }

  closeHostTools(): void {
    this.#afterUnlock = undefined;
    const openedVault = this.#state.hostTools?.section === "Keys & vaults";
    this.#app.setState({ ...this.#state, hostTools: undefined });
    if (openedVault)
      requestAnimationFrame(() => {
        if (!layerOpen() && !this.#state.hostTools) this.#app.focusActivePane();
      });
  }

  /**
   * Opens the guard helper dialog on saved host `id`: the launcher's action
   * for an agent that is unavailable for want of the helper (ADR 0045).
   */
  openGuardHelper(id: string): void {
    if (!this.#app.hosts.getSnapshot().view.hosts.some((host) => host.id === id)) return;
    this.#app.setState({ ...this.#state, guardHelper: id });
  }

  closeGuardHelper(): void {
    this.#app.setState({ ...this.#state, guardHelper: undefined });
  }

  /**
   * Opens the question that comes before a saved host is deleted: what is
   * open on it, and whether to detach or end that. A host already gone, or
   * with a delete pending, asks nothing.
   */
  askDeleteHost(id: string): void {
    const { view, pendingDeletes } = this.#app.hosts.getSnapshot();
    if (!view.hosts.some((host) => host.id === id) || pendingDeletes.has(id)) return;
    this.#app.setState({ ...this.#state, deletingHost: id });
  }

  /** Closes the delete question and deletes nothing. */
  cancelDeleteHost(): void {
    if (this.#state.deletingHost === undefined) return;
    this.#app.setState({ ...this.#state, deletingHost: undefined });
  }

  /** Panes that belong to the host, including those in a shared tab under Home. */
  #hostPanes(id: string): { tab: Tab; panes: PaneId[]; closes: boolean }[] {
    return this.#app.workspace.getSnapshot().tabs.flatMap((tab) => {
      const all = paneIds(tab.root);
      const panes = all.filter((pane) => {
        const spec = this.#app.workspace.terminal(pane)?.spec;
        return (sessionHost(spec)?.id ?? (spec ? undefined : tab.host)) === id;
      });
      return panes.length ? [{ tab, panes, closes: panes.length === all.length }] : [];
    });
  }

  /**
   * What deleting host `id` touches now: its tabs, the live sessions in
   * them, the tunnels that listen and the transfers that are not finished.
   * `transfers` is what the last read of them said. O(T + P) for T tabs and
   * P panes.
   */
  hostImpact(id: string, transfers: QuitTransfersState): HostImpact {
    const names = this.#app.tabNames.getSnapshot();
    const tabs = this.#hostPanes(id).map(({ tab, panes, closes }) => ({
      id: tab.id,
      name: names.get(tab.id) || "Terminal",
      closes,
      panes: panes.map((paneId) => {
        const pane = this.#app.tabs.closingPane(paneId);
        return { spec: pane.spec, live: pane.live, detached: pane.detached === true };
      }),
    }));
    const rules = this.#app.hosts.getSnapshot().view.hosts.find((host) => host.id === id)?.forwards;
    const tunnels: string[] = [];
    for (const forward of this.#app.forwards?.getSnapshot().running.values() ?? []) {
      if (forward.host !== id || forward.port === null) continue;
      const rule = rules?.find((item) => item.id === forward.rule);
      tunnels.push(rule ? rule.label || describeRule(rule, forward.port) : forward.rule);
    }
    return computeHostImpact({
      host: id,
      tabs,
      hostOf: (spec) => sessionHost(spec)?.id,
      tunnels,
      transfers,
    });
  }

  /**
   * Deletes saved host `id` after the question was answered: `end` ends
   * the host's tmux and Herdr sessions first, `detach` leaves them running.
   * Its other sessions end with their tabs, which close, and the host's
   * tunnels and transfers stop with it (the backend does that with the
   * delete). Rejects with the reason, and keeps the host and its tabs, when
   * a session could not be ended or the delete failed. Nothing on the host's
   * machine is deleted.
   */
  async deleteHost(id: string, how: "detach" | "end"): Promise<void> {
    if (!this.#app.hosts.getSnapshot().view.hosts.some((host) => host.id === id)) {
      throw new Error("this host was already deleted");
    }
    const selected = this.#selectionIsOn(id);
    const label =
      this.#app.hosts.getSnapshot().view.hosts.find((host) => host.id === id)?.label ?? id;
    if (how === "end")
      await this.#endHostSessions(this.#hostPanes(id).flatMap(({ panes }) => panes));
    let failure: unknown;
    try {
      await this.#app.hosts.deleteHost(id);
    } catch (error) {
      // A list read after the failure that still holds the host means it
      // stays, with its tabs. One that does not means it is gone, and its
      // tabs have nothing left to run against: they close, and the failure
      // is said once the dialog is gone.
      if (this.#app.hosts.getSnapshot().view.hosts.some((host) => host.id === id)) throw error;
      failure = error;
    }
    for (const { tab, panes, closes } of this.#hostPanes(id)) {
      if (closes) this.#app.workspace.closeTab(tab.id);
      else for (const pane of panes) this.#app.workspace.closePane(pane);
    }
    this.#app.workspace.rehomeTerminals(id);
    if (this.#state.deletingHost === id)
      this.#app.setState({ ...this.#state, deletingHost: undefined });
    if (selected) this.#fallBackToHome();
    if (failure !== undefined) this.#app.toast(`${label}: ${messageOf(failure)}`);
  }

  /**
   * Ends each distinct live runtime session of the selected panes, one after the other
   * so no two sign-in questions overlap. Throws at the first one it could
   * not end.
   */
  async #endHostSessions(panes: readonly PaneId[]): Promise<void> {
    const seen = new Set<string>();
    for (const paneId of this.#app.tabs.runtimeEndPanes(panes)) {
      const terminal = this.#app.workspace.terminal(paneId);
      if (terminal?.spec.kind === "runtime-new") {
        const { label } = terminal.spec;
        // oxlint-disable-next-line no-await-in-loop -- a create may already own a host session
        await terminal.waitForOpenOrPrompt();
        if (terminal.spec.kind === "runtime-new") {
          throw new Error(`${label}: could not confirm the session ended; the host is kept`);
        }
      }
      const key = this.#app.runtimeTabs.sessionKeyOf(paneId);
      if (key === undefined || seen.has(key)) continue;
      seen.add(key);
      // oxlint-disable-next-line no-await-in-loop -- one session at a time
      const outcome = await this.#app.runtimeTabs.end(paneId);
      if (outcome.kind === "failed") throw new Error(`${outcome.message}; the host is kept`);
      if (outcome.kind === "cancelled") {
        throw new Error("A session needs you to sign in to end it; the host is kept");
      }
    }
  }

  /** Whether what the person looks at belongs to saved host `id`. */
  #selectionIsOn(id: string): boolean {
    const active = this.#app.workspace.activeTab;
    if (active && this.#app.tabs.tabPlace(active).host === id) return true;
    const { pickedProject, pickedHost } = this.#state;
    if (pickedHost?.id === id) return true;
    return (
      pickedProject !== undefined &&
      this.#app.projects.getSnapshot().projects.some((p) => p.id === pickedProject && p.host === id)
    );
  }

  /** Shows Home once the host that was shown is gone. */
  #fallBackToHome(): void {
    const home = this.#app.projects
      .getSnapshot()
      .projects.find((p) => p.host === null && p.id === HOME_PROJECT);
    this.#app.setState({ ...this.#state, pickedProject: undefined, pickedHost: undefined });
    if (home) this.#app.tabs.selectProject(home);
  }

  /** The editor that `addHost` opened closed. */
  addHostDone(): void {
    if (!this.#state.addingHost) return;
    this.#app.setState({ ...this.#state, addingHost: false });
  }

  watchReview(): void {
    this.#app.settings.controller.subscribe(() => {
      if (this.#app.settings.controller.request?.group !== "security")
        this.#afterReview = undefined;
    });
  }
}
