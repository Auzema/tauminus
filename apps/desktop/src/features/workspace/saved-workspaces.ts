// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { connectionOf } from "@/features/hosts/host-status.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { WorkspaceSaver, templateOf, workspaceSpecOf } from "@/features/workspace/persist.ts";
import type { NamedSplits } from "@/features/workspace/pane-ratios.ts";
import { type PaneId, paneIds } from "@/features/workspace/layout.ts";
import {
  HOME_PROJECT,
  HOME_TERMINAL,
  MAX_PANES,
  MAX_PANES_PER_TAB,
  type Placement,
} from "@/features/workspace/workspace.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { SessionCommandError } from "@/ipc/index.ts";
import type {
  LoadedWorkspaceView,
  PaneLaunchSpec,
  PaneTreeSpec,
  ProjectView,
  RecentsClient,
  SessionSpec,
  SessionKeyView,
  WorkspaceSpec,
  WorkspacesClient,
} from "@/ipc/index.ts";
import type { WorkspaceAction, WindowState, WorkbenchOptions } from "@/app/window-state.ts";
import { serialDevice, specFor, plainSshSpec } from "@/features/workspace/session-place.ts";
import type { Workbench } from "@/app/workbench.ts";

function keepTerminalOnSwitch(terminal: TerminalController): boolean {
  return terminal.keepsProcessOnSwitch;
}

/** "1 tab", "2 tabs". */
function tabCount(count: number): string {
  return `${count} tab${count === 1 ? "" : "s"}`;
}

/** A shell of This computer in `project`'s folder; `shell` for this session only. */
/** The saved workspace held for Restore session, and the tab launch opened instead. */
interface HeldWorkspace {
  readonly client: WorkspacesClient;
  /** The tab launch opened in place of the workspace, when it is still the one to give up. */
  readonly launched: string | undefined;
}

/** What opening the saved tabs left: how many tabs are usable, and what stayed behind. */
interface OpenedSaved {
  /** Ids of the tabs opened from the saved ones that are not placeholders. */
  readonly usable: readonly string[];
  /** Every tab opened from the saved ones, placeholders included. */
  readonly opened: readonly string[];
  /** Saved tab ids that did not come back: unreadable, not loaded, or not fitting. */
  readonly missing: readonly string[];
  /** Why each one did not, as the notice words it. */
  readonly notes: readonly string[];
  /** The Home terminal opened because no tab did, when that happened. */
  readonly fallback: string | undefined;
  /**
   * Whether this window may save its tabs once the restore is settled. False
   * when something saved did not come back whole: saving would replace it.
   */
  readonly saving: boolean;
}

function paneCountOf(tree: PaneTreeSpec): number {
  return tree.kind === "pane" ? 1 : tree.children.reduce((sum, c) => sum + paneCountOf(c), 0);
}

/** Leaf order survives template normalization and the assignment of fresh pane IDs. */
function focusedPaneIndex(tree: PaneTreeSpec): number {
  if (tree.kind === "pane") return 0;
  const index = tree.focusedChild ?? 0;
  const child = tree.children[index];
  if (!child) return 0;
  return (
    tree.children.slice(0, index).reduce((sum, c) => sum + paneCountOf(c), 0) +
    focusedPaneIndex(child)
  );
}

/** A restored pane that opens nothing and says why. */
function unavailablePane(label: string, message: string, saved: PaneLaunchSpec): SessionSpec {
  return { kind: "unavailable", label, message, saved };
}

/** Whether a pane shows a question: a password or host key, a paste, or a failed connect. */
export function asksUser(terminal: TerminalController | undefined): boolean {
  if (!terminal) return false;
  return (
    terminal.getPrompt() !== undefined ||
    terminal.getPasteRequest() !== undefined ||
    terminal.getStatus().kind === "failed"
  );
}

/** Restores and saves this window’s workspaces and recent projects. */
export class SavedWorkspaces {
  get #state(): WindowState {
    return this.#app.getState();
  }

  readonly #app: Workbench;

  constructor(app: Workbench, options: WorkbenchOptions) {
    this.#app = app;
    this.#recents = options.recents;
  }

  /** Stops saving the open tabs, once restoring started it. */
  #workspaceClient: WorkspacesClient | undefined;

  #drainWorkspace: (() => Promise<void>) | undefined;

  #stopSaving: (() => void) | undefined;

  /** Tells the saver that what is kept of a pane changed by itself. */
  paneSpecChanged: (() => void) | undefined;

  /** The saved workspace held for Restore session, and the tab launch opened instead. */
  #heldWorkspace: HeldWorkspace | undefined;

  readonly #recents: RecentsClient | undefined;

  /**
   * Shows Start in place of the sidebar and the work area, and reads the
   * recent projects again. The tabs stay open behind it.
   */
  openStart(): void {
    if (this.#app.start.getSnapshot().open) return;
    if (this.#state.navSheet) this.#app.setState({ ...this.#state, navSheet: false });
    this.#app.start.setOpen(true);
    void this.#readRecents();
  }

  /** Puts Start away and, with `focus`, hands the keyboard to the active pane. */
  closeStart(focus = true): void {
    if (!this.#app.start.getSnapshot().open) return;
    this.#app.start.setOpen(false);
    if (focus) this.#app.focusActivePane();
  }

  async #readRecents(): Promise<void> {
    const client = this.#recents;
    if (!client) {
      this.#app.start.setRecents({ kind: "ready", ids: [] });
      return;
    }
    try {
      // A project noted a moment ago is still on its way to state.db: read
      // after it, so Start lists it first and not the list from before.
      await Promise.allSettled(this.#recentWrites);
      this.#app.start.setRecents({ kind: "ready", ids: await client.projects() });
    } catch (error) {
      this.#app.start.setRecents({ kind: "failed", message: messageOf(error) });
    }
  }

  /** Saved tabs are opening; each one turns active, which is not a use. */
  openingSaved = false;

  /** The project noted last, so showing it again writes nothing. */
  #notedRecent: string | undefined;

  /** Puts a project first among the recent ones. Home is not noted. */
  noteRecent(project: string): void {
    if (!this.#recents || project === HOME_PROJECT || project === this.#notedRecent) return;
    this.#notedRecent = project;
    const write = this.#recents
      .noteProject(project)
      .catch((error: unknown) => {
        // Shown next time it is noted; Start lists what was kept.
        if (this.#notedRecent === project) this.#notedRecent = undefined;
        console.warn("could not note a recent project", error);
      })
      .finally(() => this.#recentWrites.delete(write));
    this.#recentWrites.add(write);
  }

  /** Notes on their way to state.db; a read of the recents waits for them. */
  readonly #recentWrites = new Set<Promise<void>>();

  /** Only tabs in the saved workspace can supply session identities for recovery. */
  readonly #restoredProjects = new Map<
    string,
    { host: string | null; tmux: Map<string, { key: SessionKeyView; witness: number }> }
  >();

  readonly #dismissedSpaces = new Set<string>();

  canCheckRestoredSpace(project: ProjectView): boolean {
    if (
      !this.#app.inventory ||
      !project.host ||
      project.origin.kind !== "herdr" ||
      this.#dismissedSpaces.has(project.id) ||
      this.#restoredProjects.get(project.id)?.host !== project.host
    )
      return false;
    const link = this.#state.hostLinks.get(project.host);
    // A cold link reads as connecting: the check opens it.
    const connection = connectionOf(link)?.kind;
    return !this.#app.hostLinks || connection === "connected" || connection === "connecting";
  }

  checkRestoredSpace(project: ProjectView): void {
    if (project.host && this.canCheckRestoredSpace(project))
      void this.#app.inventory?.checkRestoredSpaces(project.host);
  }

  missingSpaceSessions(
    project: ProjectView,
  ): readonly { key: SessionKeyView; witness: number }[] | undefined {
    if (!this.canCheckRestoredSpace(project) || !project.host || project.origin.kind !== "herdr")
      return undefined;
    const saved = this.#restoredProjects.get(project.id);
    const space = project.origin.space;
    const view = this.#app.inventory?.inventoryForMissingSpace(project.host, space);
    if (
      !saved ||
      !view ||
      view.skipped !== 0 ||
      view.sessions.some((s) => s.runtime === "herdr" && s.space === space)
    )
      return undefined;
    if (!view.runtimes.some((r) => r.kind === "tmux" && r.state === "running")) return [];
    return view.sessions.flatMap((session) => {
      if (session.runtime !== "tmux" || session.witness === null) return [];
      const kept = saved.tmux.get(JSON.stringify([session.instance, session.id]));
      return kept?.witness === session.witness ? [kept] : [];
    });
  }

  dismissMissingSpace(project: ProjectView): void {
    this.#dismissedSpaces.add(project.id);
    this.#app.setState({ ...this.#state });
  }

  get canForgetRecent(): boolean {
    return this.#recents !== undefined;
  }

  freshTerminalForMissingSpace(project: ProjectView): void {
    if (this.missingSpaceSessions(project) && this.#app.tabs.newTerminalIn(project).ok)
      this.dismissMissingSpace(project);
  }

  reopenMissingSpaceTmux(project: ProjectView): void {
    const sessions = this.missingSpaceSessions(project);
    if (!project.host || !sessions?.length) return;
    const placement: Placement = { host: project.host, project: project.id, kind: "terminal" };
    let allOpened = true;
    for (const { key, witness } of sessions) {
      if (!this.#app.tabs.attachRuntimeSession(project.host, key, witness, placement).ok)
        allOpened = false;
    }
    if (allOpened) this.dismissMissingSpace(project);
  }

  async forgetMissingSpace(project: ProjectView): Promise<void> {
    if (!this.#recents || !this.missingSpaceSessions(project)) return;
    try {
      await Promise.allSettled(this.#recentWrites);
      await this.#recents.forgetProject(project.id);
      this.dismissMissingSpace(project);
      await this.#readRecents();
    } catch (error) {
      this.#app.hosts.notify(
        `Could not remove ${project.name} from recent projects: ${messageOf(error)}`,
      );
    }
  }

  /**
   * Reads the workspace the backend kept, then opens it, or with `restore`
   * false (the person chose a new terminal at launch) opens one terminal in
   * Home and holds it for Restore session. A held workspace stays in the
   * store as it was: nothing in this window is saved until Restore session
   * opens it, so a later launch or Restore session still finds it. With
   * nothing kept, or the backend out of reach, one terminal tab opens in
   * Home; see `#openSaved` for how the kept tabs open.
   */
  async restoreWorkspace(client: WorkspacesClient, restore = true): Promise<void> {
    this.#workspaceClient = client;
    // An empty list while it loads would read every saved host as deleted.
    if (this.#app.hosts.getSnapshot().status === "loading") await this.#app.hosts.load();
    let loaded: LoadedWorkspaceView | undefined;
    let failed: string | undefined;
    try {
      loaded = await client.load();
    } catch (error) {
      failed = messageOf(error);
    }
    const saved =
      loaded !== undefined &&
      (loaded.workspace.tabs.length > 0 ||
        loaded.failedTabs.length > 0 ||
        loaded.unreadableTabs.length > 0);
    const hosts = this.#app.hosts.getSnapshot();
    // A device that has hosts was used before, even with no tab kept.
    this.#app.start.setFirstLaunch(
      failed === undefined && !saved && hosts.status === "ready" && hosts.view.hosts.length === 0,
    );
    this.#markHint();
    this.#stopSaving?.();
    this.#stopSaving = undefined;
    this.#heldWorkspace = undefined;
    if (!restore && loaded !== undefined && saved) {
      let launched: string | undefined;
      if (this.#app.workspace.getSnapshot().tabs.length === 0) {
        this.#app.workspace.newTab(HOME_TERMINAL, { kind: "local", project: HOME_PROJECT });
        launched = this.#app.workspace.getSnapshot().activeTabId;
      }
      this.#heldWorkspace = { client, launched };
      this.#app.start.setRestore({ kind: "held" });
      return;
    }
    this.#app.start.setRestore(
      failed === undefined
        ? { kind: saved ? "open" : "none" }
        : { kind: "failed", message: failed },
    );
    const result = this.#openSaved(loaded, failed);
    // What came of the restore is decided before any save is queued.
    const usable =
      saved || failed !== undefined
        ? this.#settleRestore(client, failed, result, result.fallback)
        : true;
    if (usable && result.saving) this.#startSaving(client);
  }

  /**
   * Says on Start what the restore left. Everything opened: the workspace is
   * open. Some tabs did not come back: the rest is open and Start lists
   * what stayed saved. Nothing usable opened, or the workspace could not be
   * read: the window keeps a Home terminal, the saved copy stays as it is,
   * and Restore session stays available to try again. Returns whether
   * something usable is open.
   */
  #settleRestore(
    client: WorkspacesClient,
    failed: string | undefined,
    result: OpenedSaved,
    launched: string | undefined,
  ): boolean {
    if (failed !== undefined) {
      this.#heldWorkspace = { client, launched };
      this.#app.start.setRestore({ kind: "failed", message: failed });
      return false;
    }
    if (result.usable.length === 0) {
      // Placeholders would be all the window shows: they go, and a terminal
      // takes their place so the window is usable while the snapshot waits.
      for (const id of result.opened) this.#app.workspace.closeTab(id);
      let home = launched;
      if (this.#app.workspace.getSnapshot().tabs.length === 0) {
        this.#app.workspace.newTab(HOME_TERMINAL, { kind: "local", project: HOME_PROJECT });
        home = this.#app.workspace.getSnapshot().activeTabId;
      }
      this.#heldWorkspace = { client, launched: home };
      this.#app.start.setRestore({
        kind: "unusable",
        message: `Nothing in the last workspace could be opened: ${this.#missingNote(result)}. Tabs in this window are not saved until it opens`,
      });
      return false;
    }
    this.#app.start.setRestore(
      result.missing.length === 0
        ? { kind: "open" }
        : {
            kind: "partial",
            message: `Part of the last workspace is open: ${this.#missingNote(result)}. The rest stays saved${
              result.saving ? "" : ", and changes in this window are not saved for now"
            }`,
          },
    );
    return true;
  }

  #missingNote(result: OpenedSaved): string {
    return result.notes.join("; ") || "nothing was kept";
  }

  /**
   * Decides whether the first-launch hint shows in this window, and marks
   * it shown on the device the first time it does, so it shows once: a
   * later launch that again finds nothing saved does not bring it back.
   * Settings that could not be read keep it hidden, since the mark is
   * unknown. A mark that cannot be saved is tried again on dismissal.
   */
  #markHint(): void {
    const show =
      this.#app.start.getSnapshot().firstLaunch &&
      this.#app.settings.read &&
      !this.#app.settings.hintShown;
    this.#app.start.setHintHidden(!show);
    if (show) {
      this.#keepHintShown().catch((error: unknown) =>
        console.warn("the first-launch hint could not be marked shown", error),
      );
    }
  }

  async #keepHintShown(): Promise<void> {
    const client = this.#app.settings.client;
    if (!client) return;
    this.#app.settings.take(await client.set("start.hintShown", true));
  }

  /**
   * Closes the first-launch hint. It hides at once; the mark that keeps it
   * closed on later launches is saved again in case the launch's save
   * failed, and a failure is reported.
   */
  async dismissHint(): Promise<void> {
    this.#app.start.setHintHidden(true);
    if (this.#app.settings.hintShown) return;
    try {
      await this.#keepHintShown();
    } catch (error) {
      this.#app.toast(`The hint may show again on the next launch: ${messageOf(error)}`);
    }
  }

  /**
   * Restore session: opens the workspace held at launch next to the tabs
   * open now, shows its active tab, and from then on saves the open tabs as
   * a restore at launch does. Does nothing when no workspace is held.
   */
  async restoreSession(): Promise<void> {
    const held = this.#heldWorkspace;
    if (!held) return;
    if (this.#app.hosts.getSnapshot().status === "loading") await this.#app.hosts.load();
    // The workspace is read again: a retry finds what was repaired since.
    let loaded: LoadedWorkspaceView;
    try {
      loaded = await held.client.load();
    } catch (error) {
      if (this.#heldWorkspace !== held) return;
      this.#app.start.setRestore({ kind: "failed", message: messageOf(error) });
      return;
    }
    // A second press while the workspace loaded found it taken already.
    if (this.#heldWorkspace !== held) return;
    // Room is checked before either workspace changes: tabs that cannot all
    // open would leave the saved ones half open, and Start would call them
    // open with no way to try again once the person closes panes.
    const free = this.#roomForSaved(held, loaded);
    if (free !== undefined) {
      this.#app.toast(free);
      return;
    }
    this.#heldWorkspace = undefined;
    // Start stays up while the tabs open, so a restore that opens nothing
    // usable can say why on the screen the person clicked Restore on.
    this.#keepStart = true;
    let usable: boolean;
    let result: OpenedSaved;
    try {
      this.#closeUnusedLaunchTab(held.launched);
      result = this.#openSaved(loaded, undefined);
      usable = this.#settleRestore(
        held.client,
        undefined,
        result,
        result.fallback ?? held.launched,
      );
    } finally {
      this.#keepStart = false;
    }
    if (usable) {
      if (result.saving) this.#startSaving(held.client);
      this.closeStart();
    }
  }

  /** Start stays open while Restore session opens tabs and decides its outcome. */
  #keepStart = false;

  repairFolder(pane: PaneId, folder: string): string | undefined {
    const terminal = this.#app.workspace.terminal(pane);
    return terminal?.retryInFolder(folder, () => {
      this.#app.workspace.confirmPaneFolder(
        pane,
        terminal.spec,
        terminal.spec.kind === "local" ? folder : undefined,
      );
    });
  }

  finishRestorePath(confirmed = false): void {
    const repair = this.#state.restorePath;
    this.#app.setState({ ...this.#state, restorePath: undefined });
    if (!repair || !confirmed) return;
    const saved = this.#app.projects.getSnapshot().projects.find((p) => p.id === repair.project.id);
    if (!saved?.path || saved.host !== repair.project.host) return;
    const terminal = this.#app.workspace.terminal(repair.pane);
    const spec = terminal?.spec;
    if ((spec?.kind === "local" || spec?.kind === "host") && spec.folder !== undefined) {
      this.repairFolder(repair.pane, saved.path);
    } else terminal?.retryInProjectFolder();
  }

  /**
   * Why the held workspace cannot open now, or undefined when it can. The
   * panes it needs are those of every tab that can fit a tab at all, and
   * the window gives up the launch terminal when Restore session would
   * close it. A tab over the per-tab limit never fits, so it does not
   * count: retrying would not help. O(T + P) for T saved tabs, P panes.
   */
  #roomForSaved(held: HeldWorkspace, loaded: LoadedWorkspaceView): string | undefined {
    const need = loaded.workspace.tabs
      .map((tab) => (tab.kind === "diff" || tab.kind === "preview" ? 0 : paneCountOf(tab.tree)))
      .filter((count) => count <= MAX_PANES_PER_TAB)
      .reduce((sum, count) => sum + count, 0);
    const tab = this.#app.workspace.getSnapshot().tabs.find((t) => t.id === held.launched);
    const unused =
      tab?.root.kind === "pane" &&
      this.#app.workspace.terminal(tab.root.id)?.used === false &&
      this.#app.workspace.terminal(tab.root.id)?.spec.kind === "local"
        ? 1
        : 0;
    const left = MAX_PANES - (this.#app.workspace.paneCount - unused);
    if (need <= left) return undefined;
    return `The saved workspace needs ${String(need)} panes and ${String(Math.max(left, 0))} ${
      left === 1 ? "is" : "are"
    } free. Close some panes, then choose Restore session again`;
  }

  /**
   * Closes the terminal launch opened when it is still as launch left it:
   * one pane in which nothing was typed. Restore session then brings back
   * the kept tabs in its place, so each launch and restore does not add
   * one more Home terminal to what is kept. A tab that was split, or a
   * pane that was used, stays open. O(P) for P panes of that tab.
   */
  #closeUnusedLaunchTab(tabId: string | undefined): void {
    const tab = this.#app.workspace.getSnapshot().tabs.find((t) => t.id === tabId);
    if (!tab || tab.root.kind !== "pane") return;
    const terminal = this.#app.workspace.terminal(tab.root.id);
    if (terminal?.used !== false || terminal.spec.kind !== "local") return;
    this.#app.workspace.closeTab(tab.id);
  }

  /**
   * Opens the tabs the backend kept and reports what came back. It saves
   * nothing and starts no saver: the caller settles the outcome first, then
   * calls `#startSaving` only when something usable is open. A pane of a saved host opens as the host is saved now; one
   * whose host is gone, or that cannot be opened again, shows why and
   * opens nothing, never a local shell in its place. Each tab opens where it
   * was placed. A pane of that host starts in the tab's project, and a local
   * pane in a remote tab starts in Home. With no tab open after that, one terminal
   * tab opens in Home. A tab that did not load stays in the store, which
   * writes it back on every save, so saving may go on. When other kept tabs
   * did not come back (the load failed, a tab did not read, or tabs did not
   * fit), `saving` is false, so the store keeps them.
   */
  #openSaved(
    loaded: LoadedWorkspaceView | undefined,
    failed: string | undefined,
    serialPanes?: ReadonlyMap<string, PaneId>,
  ): OpenedSaved {
    const ready = this.#app.hosts.getSnapshot().status === "ready";
    const hosts = this.#app.hosts.getSnapshot().view.hosts;
    const missing = new Set(loaded?.missingHosts ?? []);
    const gone = new Set<string>();
    this.#restoredProjects.clear();
    this.#dismissedSpaces.clear();
    const open = (
      launch: PaneLaunchSpec,
      placement: Placement,
      tabFolder: string | null | undefined,
    ): SessionSpec => {
      switch (launch.kind) {
        case "preview":
          return unavailablePane("Web preview", "A preview opens in its own tab.", launch);
        case "diff":
          return unavailablePane("Diff", "A diff opens in its own tab.", launch);
        case "local": {
          const folder = launch.folder ?? (placement.host === null ? tabFolder : undefined);
          return {
            kind: "local",
            ...(folder != null ? { folder } : {}),
            project: placement.host === null ? (placement.project ?? HOME_PROJECT) : HOME_PROJECT,
          };
        }
        case "serial":
          return { kind: "serial", port: launch.port };
        case "unavailable":
          return unavailablePane(
            launch.label,
            launch.reason === "plainAgentExited"
              ? "The previous agent terminal has ended."
              : launch.reason === "plainAgent"
                ? launch.conversation?.hostId === null
                  ? "The previous local agent terminal has ended."
                  : "The previous agent terminal cannot be reattached. The remote process is unverified."
                : launch.reason === "connectionNotSaved"
                  ? "This pane was opened over a connection typed in by hand, which is not kept. Choose a saved host to open it."
                  : "This pane cannot be restored. Choose New tab to start a new session.",
            launch,
          );
        default: {
          if (!ready) {
            return unavailablePane("Saved host", "The saved hosts could not be read.", launch);
          }
          const host = missing.has(launch.hostId)
            ? undefined
            : hosts.find((h) => h.id === launch.hostId);
          if (!host) {
            gone.add(launch.hostId);
            return unavailablePane(
              "Deleted host",
              "The saved host this pane opened is gone.",
              launch,
            );
          }
          if (launch.kind === "session") {
            // A restore only attaches: the host is asked whether this key still
            // holds, and a tab whose key does not read stays as a placeholder.
            const readable =
              launch.instance !== "" &&
              launch.runtimeId !== "" &&
              launch.witness !== null &&
              Number.isSafeInteger(launch.witness) &&
              launch.witness >= 0;
            if (!readable) {
              return unavailablePane(host.label, "This session's key could not be read.", launch);
            }
            if (
              placement.host === launch.hostId &&
              launch.witness !== null &&
              launch.instance.startsWith("tmux:")
            ) {
              this.#restoredProjects
                .get(placement.project)
                ?.tmux.set(JSON.stringify([launch.instance, launch.runtimeId]), {
                  key: { instance: launch.instance, runtimeId: launch.runtimeId },
                  witness: launch.witness,
                });
            }
            return {
              kind: "runtime",
              hostId: host.id,
              label: host.label,
              key: { instance: launch.instance, runtimeId: launch.runtimeId },
              witness: launch.witness ?? 0,
              ...(launch.conversation ? { conversation: launch.conversation } : {}),
              ...(launch.detached === true ? { detached: true } : {}),
              // A Herdr tab waits for the person's Rescan or Start core: a
              // restore runs no Herdr command, which could start a stopped core.
              ...(launch.detached !== true && launch.instance.startsWith("herdr:")
                ? { waiting: true }
                : {}),
              ...(placement.host === host.id && placement.project !== null
                ? { project: placement.project }
                : {}),
            };
          }
          const folder =
            launch.folder ?? (placement.host === launch.hostId ? tabFolder : undefined);
          const spec =
            launch.transport === "plainSsh"
              ? (plainSshSpec(host) ?? "This host has no SSH target.")
              : specFor(host);
          if (typeof spec === "string") return unavailablePane(host.label, spec, launch);
          if (
            spec.kind === "host" &&
            placement.host === spec.hostId &&
            placement.project !== null
          ) {
            return {
              ...spec,
              project: placement.project,
              ...(folder == null && placement.project !== HOME_PROJECT
                ? { restoreProjectFolder: true }
                : {}),
              ...(folder != null ? { folder } : {}),
            };
          }
          if (folder != null) {
            return spec.kind === "host"
              ? { ...spec, folder }
              : unavailablePane(
                  host.label,
                  "This transport cannot restore the saved working directory.",
                  launch,
                );
          }
          return spec;
        }
      }
    };
    let active: string | undefined;
    const restoredIds = new Map<string, string>();
    const diffOpeners = new Map<string, string | undefined>();
    let skipped = 0;
    const unreadableIds = new Set(loaded?.unreadableTabs ?? []);
    const opened: string[] = [];
    const usable: string[] = [];
    const notBack: string[] = [];
    this.openingSaved = true;
    for (const tab of loaded?.workspace.tabs ?? []) {
      const placement: Placement = { host: tab.hostId, project: tab.projectId, kind: tab.kind };
      if (!this.#restoredProjects.has(tab.projectId)) {
        this.#restoredProjects.set(tab.projectId, { host: tab.hostId, tmux: new Map() });
      }
      if (tab.kind === "preview") {
        const rule =
          tab.tree.kind === "pane" && tab.tree.launch.kind === "preview"
            ? tab.tree.launch.rule
            : undefined;
        const id = this.#app.workspace.openPreview(placement, rule ?? undefined, {
          restored: true,
          savedId: tab.id,
          name: tab.title,
        });
        if (id) {
          restoredIds.set(tab.id, id);
          opened.push(id);
          if (unreadableIds.has(tab.id)) notBack.push(tab.id);
          else usable.push(id);
          if (tab.id === loaded?.workspace.activeTab) active = id;
        }
        continue;
      }
      if (tab.kind === "diff") {
        if (tab.tree.kind !== "pane" || tab.tree.launch.kind !== "diff") {
          skipped++;
          notBack.push(tab.id);
          continue;
        }
        const document = tab.tree.launch;
        const scope = document.scope ?? "head";
        if (scope !== "head" && scope !== "staged" && scope !== "unstaged") {
          skipped++;
          notBack.push(tab.id);
          continue;
        }
        const id = this.#app.workspace.openDiff(
          { id: tab.projectId, host: tab.hostId, path: document.root },
          document.path,
          scope,
          document.editorPath ?? undefined,
          {
            restored: true,
            savedId: tab.id,
            name: tab.title,
            ...(document.opener ? { opener: document.opener } : {}),
          },
        );
        if (id === undefined) {
          skipped++;
          notBack.push(tab.id);
          continue;
        }
        restoredIds.set(tab.id, id);
        diffOpeners.set(id, document.opener ?? undefined);
        opened.push(id);
        usable.push(id);
        if (tab.id === loaded?.workspace.activeTab) active = id;
        continue;
      }
      const template = templateOf(tab.tree, (launch) => open(launch, placement, tab.folder));
      if (
        this.#app.workspace.openTemplate(
          template,
          placement,
          {
            name: tab.title,
            restored: true,
            savedId: tab.id,
            ...(tab.folder != null ? { folder: tab.folder } : {}),
            focusedPaneIndex: focusedPaneIndex(tab.tree),
          },
          serialPanes
            ? (spec) =>
                spec?.kind === "serial" ? serialPanes.get(serialDevice(spec.port.path)) : undefined
            : undefined,
        ).ok
      ) {
        const id = this.#app.workspace.activeTab?.id;
        if (id !== undefined) {
          restoredIds.set(tab.id, id);
          opened.push(id);
          if (unreadableIds.has(tab.id)) notBack.push(tab.id);
          else usable.push(id);
        }
        if (tab.id === loaded?.workspace.activeTab) active = id;
      } else {
        skipped += 1;
        notBack.push(tab.id);
      }
    }
    for (const [id, opener] of diffOpeners)
      this.#app.workspace.restoreDiffOpener(id, opener ? restoredIds.get(opener) : undefined);
    if (active) this.#app.workspace.activateTab(active);
    this.openingSaved = false;
    const shown = this.#app.workspace.activeTab;
    const shownProject = shown ? this.#app.tabs.tabPlace(shown).project : null;
    if (shownProject !== null) this.noteRecent(shownProject);
    let fallback: string | undefined;
    if (this.#app.workspace.getSnapshot().tabs.length === 0) {
      this.#app.workspace.newTab(HOME_TERMINAL, { kind: "local", project: HOME_PROJECT });
      fallback = this.#app.workspace.getSnapshot().activeTabId;
    }
    const failedTabs = loaded?.failedTabs ?? [];
    notBack.push(...failedTabs.map((f) => f.id));
    const result = (saving: boolean): OpenedSaved => ({
      usable,
      opened,
      missing: notBack,
      notes,
      fallback,
      saving,
    });
    const keptTabs = failedTabs.filter((f) => f.kept).length;
    const droppedTabs = failedTabs.length - keptTabs;
    const unreadable = loaded?.unreadableTabs.length ?? 0;
    const notes = [
      ...(gone.size > 0
        ? [`${gone.size} saved host${gone.size === 1 ? " is" : "s are"} gone`]
        : []),
      ...(unreadable > 0 ? [`${tabCount(unreadable)} could not be read`] : []),
      ...(keptTabs > 0
        ? [`${tabCount(keptTabs)} did not load and ${keptTabs === 1 ? "is" : "are"} kept as saved`]
        : []),
      ...(droppedTabs > 0
        ? [
            `${tabCount(droppedTabs)} could not be kept by the store and ${droppedTabs === 1 ? "stays" : "stay"} as saved`,
          ]
        : []),
      ...(skipped > 0 ? [`${tabCount(skipped)} did not fit under the pane limit`] : []),
    ];
    this.#stopSaving?.();
    this.#stopSaving = undefined;
    // What did not come back is still in the store. Saving now would replace
    // it, so this window keeps its changes to itself. Unreadable tabs are
    // only those whose placeholder entered the workspace. A failed tab the
    // store can hold is written back by the backend and does not turn saving
    // off; one it refuses (`kept` false) would be dropped by the next save,
    // so it does.
    if (failed !== undefined || unreadable > 0 || skipped > 0 || droppedTabs > 0) {
      const why =
        failed === undefined
          ? `Restored tabs: ${notes.join("; ")}`
          : `The open tabs could not be restored: ${failed}`;
      this.#app.hosts.notify(
        `${why}. Tabs in this window are not saved, so the kept ones stay as they are`,
      );
      return result(false);
    }
    if (notes.length > 0) this.#app.hosts.notify(`Restored tabs: ${notes.join("; ")}`);
    return result(true);
  }

  #workspaceSpec(splits?: NamedSplits): WorkspaceSpec {
    const { workspace, runtimeTabs } = this.#app;
    return workspaceSpecOf(
      workspace.getSharedSnapshot(),
      (pane) => workspace.terminal(pane)?.spec,
      (pane) => runtimeTabs.isDetached(pane),
      // A tmux control client saves one attachment. Another window may be
      // first on reattach, so a window's name stays with its live pane.
      (pane) => (workspace.terminal(pane)?.tmuxControlPane ? undefined : workspace.paneName(pane)),
      splits,
    );
  }

  /**
   * Saves the open tabs on every change, from now on. Called once a restore
   * is settled and only when something usable is open: a snapshot held for
   * retry (nothing usable opened, or unreadable) is never written over, and
   * a save is never queued before that is known.
   */
  #startSaving(client: WorkspacesClient): void {
    this.#stopSaving?.();
    this.#stopSaving = undefined;
    const saver = new WorkspaceSaver(
      client,
      () => this.#workspaceSpec(),
      (error) => {
        if (this.#drainWorkspace !== drain) return;
        this.#app.toast(
          error instanceof SessionCommandError && error.code === "limit_reached"
            ? "The workspace is too large to save. Shorten a pane name or close a pane to retry."
            : "Workspace changes could not be saved. The next change will retry the save.",
        );
      },
    );
    const drain = () => saver.drain();
    this.#drainWorkspace = drain;
    const stop = this.#app.workspace.subscribe(() => saver.changed());
    this.paneSpecChanged = () => saver.changed();
    this.#app.runtimeTabs.onKeptChange = this.paneSpecChanged;
    this.#stopSaving = () => {
      stop();
      this.paneSpecChanged = undefined;
      this.#drainWorkspace = undefined;
      this.#app.runtimeTabs.onKeptChange = undefined;
    };
    saver.changed();
    // A change still on its way when the window closes reaches the backend
    // before its last write.
    client
      .onClose(async () => {
        await Promise.all([saver.drain(), this.#app.workspace.drainPaneRatios()]);
      })
      .catch((error: unknown) => {
        console.warn("could not watch for the window closing", error);
      });
  }

  get namedWorkspaces(): WorkspacesClient | undefined {
    return this.#workspaceClient;
  }

  setWorkspaceAction(action: WorkspaceAction | undefined): void {
    this.#app.setState({ ...this.#state, workspaceAction: action });
  }

  async saveNamedWorkspace(name: string): Promise<void> {
    const client = this.#workspaceClient;
    if (!client) throw new Error("Workspace storage is unavailable.");
    const splits: NamedSplits = new Map();
    const snapshot = this.#workspaceSpec(splits);
    await this.#app.workspace.captureNamedRatios(splits, snapshot.tabs, (pane) =>
      this.#app.runtimeTabs.windowKey(pane),
    );
    await client.saveNamed(name, snapshot);
  }

  #switchingNamed = false;

  async openNamedWorkspace(id: string): Promise<boolean> {
    if (this.#switchingNamed) throw new Error("Another workspace is opening.");
    this.#switchingNamed = true;
    try {
      const client = this.#workspaceClient;
      if (!client) throw new Error("Workspace storage is unavailable.");
      const loaded = await client.loadNamed(id);
      if (loaded.failedTabs.length) throw new Error(loaded.failedTabs[0]!.why);
      await this.#drainWorkspace?.();
      if (this.#workspaceClient !== client || this.#state.workspaceAction !== "open") return false;
      this.#planNamedSwitch(loaded);
      const opening: Promise<void>[] = [];
      this.#app.workspace.forEachTerminal((terminal) =>
        opening.push(terminal.waitForRuntimeOpen()),
      );
      try {
        await Promise.all(opening);
      } catch (error) {
        // A prompt can arrive after the user hid the tab that owns it. Reveal it
        // before detaching anything so its original connection can finish.
        for (const tab of this.#app.workspace.getSnapshot().tabs) {
          const pending = paneIds(tab.root).find((paneId) => {
            const pane = this.#app.workspace.terminal(paneId);
            return (
              (pane?.spec.kind === "runtime" || pane?.spec.kind === "runtime-new") &&
              pane.getPrompt()
            );
          });
          if (pending) {
            this.setWorkspaceAction(undefined);
            this.#app.tabs.showTab(tab.id);
            this.#app.workspace.focusPane(pending);
            this.#app.toast("Answer the SSH prompt, then open the workspace again.");
            return false;
          }
        }
        throw error;
      }
      await this.#app.runtimeTabs.detachForWorkspaceSwitch();
      const releasing: Promise<void>[] = [];
      this.#app.workspace.forEachTerminal((terminal) =>
        releasing.push(terminal.releaseRuntimeForSwitch()),
      );
      const outcomes = await Promise.allSettled(releasing);
      const failure = outcomes.find((outcome) => outcome.status === "rejected");
      if (failure)
        throw new Error(`Could not detach the current session: ${messageOf(failure.reason)}`);
      if (this.#workspaceClient !== client || this.#state.workspaceAction !== "open") return false;
      // A process can exit or a tab can change while the backend detaches its client.
      for (
        let pending = this.#app.terminalInput.broadcast.clearForLayoutChange();
        pending;
        pending = this.#app.terminalInput.broadcast.clearForLayoutChange()
      ) {
        // oxlint-disable-next-line no-await-in-loop -- a pane may rejoin while a previous removal is pending.
        await pending;
        if (this.#workspaceClient !== client || this.#state.workspaceAction !== "open")
          return false;
      }
      const reuse = this.#planNamedSwitch(loaded);
      this.#stopSaving?.();
      this.#heldWorkspace = undefined;
      this.#app.workspace.leaveLayout(keepTerminalOnSwitch);
      this.#app.workspace.restoreNamedRatios(loaded.workspace.tabs);
      const result = this.#openSaved(loaded, undefined, reuse);
      if (result.saving) this.#startSaving(client);
      this.#app.start.setRestore({ kind: "open" });
      this.closeStart(false);
      return true;
    } finally {
      this.#switchingNamed = false;
    }
  }

  #planNamedSwitch(loaded: LoadedWorkspaceView): ReadonlyMap<string, PaneId> {
    const ports = new Map<
      string,
      { id: PaneId; port: Extract<SessionSpec, { kind: "serial" }>["port"] }
    >();
    const remember = (id: PaneId, controller: TerminalController) => {
      const spec = controller.spec;
      if (spec.kind === "serial" && keepTerminalOnSwitch(controller)) {
        ports.set(serialDevice(spec.port.path), { id, port: spec.port });
      }
    };
    for (const { paneId, terminal } of this.#app.workspace.getRetainedTerminals())
      remember(paneId, terminal);
    for (const tab of this.#app.workspace.getSharedSnapshot().tabs) {
      for (const id of paneIds(tab.root)) {
        const terminal = this.#app.workspace.terminal(id);
        if (terminal) remember(id, terminal);
      }
    }
    // An empty snapshot opens a fresh Home terminal.
    let need = loaded.workspace.tabs.length === 0 ? 1 : 0;
    const requested = new Set<string>();
    const reuse = new Map<string, PaneId>();
    const visit = (tree: PaneTreeSpec) => {
      if (tree.kind === "split") {
        tree.children.forEach(visit);
        return;
      }
      need++;
      if (tree.launch.kind !== "serial") return;
      const port = tree.launch.port;
      const device = serialDevice(port.path);
      if (requested.has(device))
        throw new Error(`The saved workspace opens ${port.path} more than once.`);
      requested.add(device);
      const existing = ports.get(device);
      if (!existing) return;
      const current = existing.port;
      if (
        current.baud !== port.baud ||
        current.dataBits !== port.dataBits ||
        current.parity !== port.parity ||
        current.stopBits !== port.stopBits ||
        current.flow !== port.flow ||
        (current.encoding ?? null) !== (port.encoding ?? null)
      ) {
        throw new Error(
          `The running terminal on ${port.path} uses different settings. Return to that terminal and close it before opening this workspace.`,
        );
      }
      reuse.set(device, existing.id);
    };
    for (const tab of loaded.workspace.tabs)
      if (tab.kind !== "diff" && tab.kind !== "preview") visit(tab.tree);
    if (need - reuse.size + this.#app.workspace.retainedCount(keepTerminalOnSwitch) > MAX_PANES) {
      throw new Error(
        "The saved workspace and the running terminals exceed the pane limit. Close a terminal before opening this workspace.",
      );
    }
    return reuse;
  }

  dispose(): void {
    this.#workspaceClient = undefined;
    this.#stopSaving?.();
  }
  watchStart(): void {
    // Start gives way to the work it led to: another active tab, or a
    // picked project or host. The project shown is noted as recent.
    // O(1) per change, and O(P) to place a newly active tab.
    let startTab = this.#app.workspace.getSnapshot().activeTabId;
    this.#app.workspace.subscribe(() => {
      const active = this.#app.workspace.activeTab;
      if (active?.id === startTab) return;
      startTab = active?.id;
      if (!this.#keepStart) this.closeStart();
      const project = active ? this.#app.tabs.tabPlace(active).project : null;
      if (project !== null && !this.openingSaved) this.noteRecent(project);
    });
    let startPicked = [this.#state.pickedProject, this.#state.pickedHost?.id];
    this.#app.subscribe(() => {
      const picked = [this.#state.pickedProject, this.#state.pickedHost?.id];
      if (picked[0] === startPicked[0] && picked[1] === startPicked[1]) return;
      startPicked = picked;
      if ((picked[0] !== undefined || picked[1] !== undefined) && !this.#keepStart) {
        this.closeStart();
      }
    });
  }
}
