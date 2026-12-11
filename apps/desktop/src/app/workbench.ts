// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  agentsClient,
  type AgentsClient,
  type GuardClient,
  guardClient,
  type FilesClient,
  type HostLinkClient,
  type HostsView,
  type LifecycleClient,
  type InstallClient,
  type HostDependenciesClient,
  type PreflightClient,
  type SessionSpec,
  type RecordingsClient,
  type SerialClient,
  type RuntimeClient,
} from "@/ipc/index.ts";
import { type Keymap, type Platform, detectPlatform } from "@/features/keymap/keymap.ts";
import { loadKeymap } from "@/features/keymap/editing.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { ZmodemHub } from "@/features/terminal/zmodem.ts";
import { TabNames } from "@/features/workspace/tab-names.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import type { Workspace } from "@/features/workspace/workspace.ts";
import { type Opened } from "@/features/workspace/workspace.ts";
import { HostsStore } from "@/features/hosts/hosts-store.ts";
import { CloudMachinesStore } from "@/features/hosts/cloud-machines-store.ts";
import { InventoryStore } from "@/features/hosts/inventory-store.ts";
import { agentKeyId } from "@/ipc/agents.ts";
import { HeldCalls } from "@/features/agents/held-calls.ts";
import { AgentsStore } from "@/features/agents/agents-store.ts";
import { AvatarStore } from "@/features/hosts/avatar-store.ts";
import { HostSystems } from "@/features/hosts/host-systems.ts";
import { ProjectsStore } from "@/features/hosts/projects-store.ts";
import type { TreeState } from "@/features/hosts/tree-state.ts";
import { VaultStore } from "@/features/vault/vault-store.ts";
import { SyncStore } from "@/features/sync/sync-store.ts";
import { UpdatesStore } from "@/features/updates/updates-store.ts";
import { ForwardsStore } from "@/features/forwards/forwards-store.ts";
import { SnippetsStore } from "@/features/snippets/snippets-store.ts";
import { TriggersStore } from "@/features/triggers/triggers-store.ts";
import { CapturesStore } from "@/features/triggers/captures-store.ts";
import { INSPECTOR_WIDTH } from "@/app/frame.ts";
import { CommandRegistry, registerCommands } from "@/app/commands.ts";
import { MigrationNoticeStore } from "@/app/migration-notice-store.ts";
import { RuntimeTabs } from "@/app/runtime-tabs.ts";
import { SettingsHub } from "@/features/settings-dialog/hub.ts";
import { StartStore } from "@/features/start/start-store.ts";
import type { PaletteScope, WindowState, LocalOs, WorkbenchOptions } from "@/app/window-state.ts";
import { legacySidebar, WindowLayout } from "@/features/sidebar/window-layout.ts";
import { TabController } from "@/features/workspace/tab-controller.ts";
import { PreviewController } from "@/features/preview/preview-controller.ts";
import { SavedWorkspaces } from "@/features/workspace/saved-workspaces.ts";
import { HostActions } from "@/features/hosts/host-actions.ts";
import { BroadcastInput } from "@/features/terminal/broadcast-input.ts";
import { TerminalTools } from "@/features/terminal/terminal-tools.ts";
import { WindowLifecycle } from "@/features/lifecycle/window-controller.ts";
import { DiffNoteDelivery } from "@/features/inspector/diff-note-delivery.ts";
import { InspectorRequests } from "@/features/inspector/inspector-requests.ts";
import { AgentChatStore, chatPaneContext } from "@/features/agents/agent-chat-store.ts";
import { AgentActivityController } from "@/features/agents/activity-controller.ts";
import { createWorkspace } from "@/features/workspace/create-workspace.ts";
import { AgentContext } from "@/features/agents/agent-context.ts";
import { SerialPicker } from "@/features/serial/picker.ts";

/** The system This computer runs, read from the webview's user agent. */
function localOsOf(userAgent: string): LocalOs {
  if (/\bMac OS X\b|\bMacintosh\b/u.test(userAgent)) return "macOS";
  if (/\bWindows\b/u.test(userAgent)) return "Windows";
  return "Linux";
}

/** Toasts kept for a view that is not drawn yet: as many as the toast shows. */
const TOASTS_HELD = 4;

/** The dependencies and shared view state of one desktop window. */
export class Workbench {
  readonly chat: AgentChatStore;
  readonly diffNotes: DiffNoteDelivery;
  readonly tabs: TabController;
  readonly preview: PreviewController;
  readonly savedWorkspaces: SavedWorkspaces;
  readonly hostActions: HostActions;
  readonly terminalInput: BroadcastInput;
  readonly terminalTools: TerminalTools;
  readonly windowLayout: WindowLayout;
  readonly windowLifecycle: WindowLifecycle;
  readonly agentActivity: AgentActivityController;
  readonly agentContext: AgentContext;
  readonly serialPicker: SerialPicker;

  constructor(options: WorkbenchOptions) {
    this.chat = new AgentChatStore(
      (pane) => chatPaneContext(this, pane),
      (message) => this.toast(message),
      options.chat,
    );
    this.diffNotes = new DiffNoteDelivery(this, options, this.chat);
    this.tabs = new TabController(this, options);
    this.preview = new PreviewController(this, options);
    this.savedWorkspaces = new SavedWorkspaces(this, options);
    this.hostActions = new HostActions(this);
    this.terminalInput = new BroadcastInput(this, options);
    this.terminalTools = new TerminalTools(this, options);
    this.windowLayout = new WindowLayout(this, options);
    this.windowLifecycle = new WindowLifecycle(this);
    this.agentActivity = new AgentActivityController(this);
    this.agentContext = new AgentContext(this);
    this.serialPicker = new SerialPicker();
    this.platform = detectPlatform(options.userAgent);
    this.hostSystems = new HostSystems(options.preflight);
    // Every inventory a check returns also tells the host rows its system.
    this.preflight = this.hostSystems.client;
    this.agents = options.agents ?? agentsClient;
    this.guard = options.guard ?? guardClient;
    this.dependencies = options.dependencies;
    this.installs = options.installs;
    this.hosts = new HostsStore(options.hosts);
    this.cloudMachines = options.cloudMachines
      ? new CloudMachinesStore(options.cloudMachines)
      : undefined;
    this.hostLinks = options.hostLinks;
    this.lifecycle = options.lifecycle;
    this.inventory = options.inventory
      ? new InventoryStore(options.inventory, options.hostLinks, (message) =>
          this.hosts.notify(message),
        )
      : undefined;
    this.agentSessions = options.agentSessions
      ? new AgentsStore(options.agentSessions, options.initialLayoutClass)
      : undefined;
    this.heldCalls = new HeldCalls(
      this.guard,
      (reason) => this.toast(reason),
      (call) => {
        const row = this.agentSessions
          ?.backendRows()
          .find((agent) => agent.key.hostId === call.hostId && agent.agent === call.agent);
        const key = row && agentKeyId(row.key);
        if (key && (this.agentActivity.shownAgent === key || this.agentSessions?.isCancelling(key)))
          return;
        const scope = JSON.stringify([
          "held tool call",
          call.hostId,
          row?.projectId ?? key ?? call.agent,
        ]);
        if (this.terminalTools.notices.allow(scope, Date.now()) === true)
          this.toast("An agent needs permission to run a tool call.");
      },
    );
    if (this.agentSessions) {
      const agents = this.agentSessions;
      this.heldCalls.subscribe(() => agents.setHeldCalls(this.heldCalls.getSnapshot()));
      this.heldCalls.start();
      agents.start();
    }
    this.projects = new ProjectsStore(options.projects);
    this.avatars = new AvatarStore(options.projects);
    // Each list the backend sends drops the avatars of projects and paths
    // it no longer has. A list that failed shows Home only and keeps them.
    this.projects.subscribe(() => {
      const { status, projects } = this.projects.getSnapshot();
      if (status === "ready") {
        this.avatars.retain(projects);
        this.chat.reconcile();
      }
    });
    this.localOs = localOsOf(options.userAgent);
    this.vault = new VaultStore(
      options.vault,
      undefined,
      options.settings ? undefined : options.storage,
      options.settings
        ? async (minutes) => {
            const views = await options.settings!.set("vault.idleMinutes", minutes);
            this.settings.take(views);
          }
        : undefined,
    );
    this.files = options.files;
    this.forwards = options.forwards
      ? new ForwardsStore(options.forwards, (retry) => this.hostActions.unlockVaultThen(retry))
      : undefined;
    this.snippets = options.snippets ? new SnippetsStore(options.snippets) : undefined;
    // A sync may have brought other devices' hosts, projects and snippets.
    this.sync = options.sync
      ? new SyncStore(options.sync, () => {
          void this.hosts.load();
          void this.projects.load();
          void this.snippets?.load();
          void this.settings.load();
        })
      : undefined;
    this.triggers = options.triggers
      ? new TriggersStore(options.triggers, () => this.terminalTools.refreshHighlights())
      : undefined;
    this.updates = options.updates ? new UpdatesStore(options.updates, options.storage) : undefined;
    void this.updates?.loadVersion();
    this.deviceView = options.deviceView;
    this.serial = options.serial;
    this.recordings = options.recordings;
    this.zmodem = options.zmodem ? new ZmodemHub(options.zmodem) : undefined;
    this.runtime = options.runtime;
    this.#state = {
      unshownWindowActivity: new Map(),
      needsInputOpen: false,
      paletteOpen: false,
      paletteScope: "all",
      tabLauncher: undefined,
      sidebar: legacySidebar(options.storage),
      inspectorWidth: INSPECTOR_WIDTH,
      capturesOpen: false,
      frameMode: "wide",
      navSheet: false,
      addingHost: false,
      addHostMode: "create",
      treeFocus: 0,
      pickedProject: undefined,
      pickedHost: undefined,
      closing: undefined,
      maximized: undefined,
      sessionInfo: undefined,
      sharing: undefined,
      filesBehind: new Set(),
      fileTabs: new Map(),
      // The defaults until the settings store is read.
      keymap: loadKeymap(undefined, this.platform).keymap,
      quitDialogOpen: false,
      windowMaximized: false,
      lifecycleStatus: { trayAvailable: true, linuxTrayFallback: false, maximized: false },
      closeBehavior: "tray",
      minimizeBehavior: "taskbar",
      hostLinks: new Map(),
      lastConfirmedRuntimes: new Map(),
      lastLive: new Map(),
      quitTransfers: { kind: "ready", transfers: [] },
    };
    this.settings = new SettingsHub(
      options.settings,
      options.root,
      () => {
        this.workspace.forEachTerminal((terminal) => terminal.refreshTheme());
        this.avatars.setEnabled(this.settings.showAvatars);
        this.windowLifecycle.syncWindowBehaviors();
      },
      (text) => this.#takeKeymap(text),
    );
    let hostsSeen: HostsView | undefined;
    const refreshHostSystems = () => {
      if (!this.preflight || !hostsSeen) return;
      const users = new Map(this.vault.getSnapshot().identities.map((i) => [i.id, i.user]));
      this.hostSystems.retain(hostsSeen, (id) => this.settings.connectionDefaults(id), users);
    };
    const stopHosts = this.hosts.subscribe(() => {
      const { status, view } = this.hosts.getSnapshot();
      if (status !== "ready" || view === hostsSeen) return;
      hostsSeen = view;
      refreshHostSystems();
      this.terminalTools.refreshHighlights();
      // A reload of the host file may have found settings this build drops.
      void this.migration?.load();
    });
    const stopSettings = this.settings.onConnectionsChange(refreshHostSystems);
    const stopVault = this.vault.subscribe(refreshHostSystems);
    this.#stopHostSystems = () => {
      stopHosts();
      stopSettings();
      stopVault();
    };
    this.windowLifecycle.watchLifecycle(options);
    this.hostActions.watchReview();
    // Under "system" the OS can switch light and dark at any time; the
    // terminals re-read their colors then, as they do for a chosen theme.
    const scheme = options.root.ownerDocument.defaultView?.matchMedia?.(
      "(prefers-color-scheme: dark)",
    );
    if (scheme) {
      const onScheme = () => {
        if (this.settings.theme === "system") {
          this.workspace.forEachTerminal((terminal) => terminal.refreshTheme());
        }
      };
      scheme.addEventListener("change", onScheme);
      this.#stopScheme = () => scheme.removeEventListener("change", onScheme);
    }
    this.workspace = createWorkspace(this, options);
    if (options.layout)
      this.workspace.usePaneRatios(
        options.layout,
        (why) => this.hosts.notify(`Pane sizes could not be stored or read: ${why}`),
        options.initialLayoutClass,
      );
    this.runtimeTabs = new RuntimeTabs({
      refreshAgentCheckout: (host, selection) =>
        this.projects.refreshAgentCheckout(host, selection),
      workspace: this.workspace,
      client: this.runtime,
      notify: (message) => this.hosts.notify(message),
      toast: (message) => this.#toast(message),
      folderOf: (tab, hostId) =>
        tab.host === hostId
          ? this.projects
              .getSnapshot()
              .projects.find((p) => p.id === tab.project && p.host === tab.host)?.path
          : undefined,
    });
    this.migration = options.migrationNotice
      ? new MigrationNoticeStore(options.migrationNotice)
      : undefined;
    void this.migration?.load();
    this.tabNames = new TabNames(this.workspace);
    this.agentActivity.watchSessions();
    this.workspace.subscribe(() => this.tabs.syncWatched());
    this.terminalTools.watchHistoryPolicy();
    // A closed pane leaves the broadcast. Read from the layout, which
    // changes before the pane is disposed. O(P), P ≤ 64.
    this.workspace.subscribe(() => {
      const open = new Set(this.workspace.getSnapshot().tabs.flatMap((t) => paneIds(t.root)));
      const allTabs = this.workspace.getSharedSnapshot().tabs;
      this.terminalTools.retainHistory(allTabs);
      this.terminalInput.retain(open);
      this.chat.reconcile();
    });
    this.tabs.watchSelection();
    this.savedWorkspaces.watchStart();
    registerCommands(this);
  }

  /** Every command, keyed by id; see `commands.ts`. */
  readonly commands = new CommandRegistry();
  /** Asks the Inspector to show a project's Files or Changes. */
  readonly inspectorRequests = new InspectorRequests();

  readonly workspace: Workspace<TerminalController, SessionSpec>;

  /** What each tab is called in the strip and the host tree. */
  readonly tabNames: TabNames<TerminalController, SessionSpec>;

  readonly hosts: HostsStore;
  readonly cloudMachines: CloudMachinesStore | undefined;

  readonly hostLinks: HostLinkClient | undefined;

  readonly lifecycle: LifecycleClient | undefined;

  /** The tmux sessions of each saved host, and the scans that read them. */
  readonly inventory: InventoryStore | undefined;

  /**
   * The agent sessions of every host, as the Agents region reads them; without
   * it the region is hidden. Distinct from `agents` below, the client factory
   * the tab strip reads a tab's live status through.
   */
  readonly agentSessions: AgentsStore | undefined;

  readonly heldCalls: HeldCalls;

  /** The projects the host tree shows. */
  readonly projects: ProjectsStore;

  /** Each project row's forge mark and GitHub owner avatar. */
  readonly avatars: AvatarStore;

  /** Which branches of the host tree are open on this device. */
  get tree(): TreeState {
    return this.windowLayout.tree;
  }

  readonly localOs: LocalOs;

  readonly vault: VaultStore;

  /** Sync with other devices, when this window has a backend for it. */
  readonly sync: SyncStore | undefined;

  /** Files on hosts, when this window has a backend for them. */
  readonly files: FilesClient | undefined;

  /** Port forwarding, when this window has a backend for it. */
  readonly forwards: ForwardsStore | undefined;

  /** Saved snippets, when this window has a backend for them. */
  readonly snippets: SnippetsStore | undefined;

  /** Highlight sets, when this window has a backend for them. */
  readonly triggers: TriggersStore | undefined;

  /** Lines capture rules kept. */
  readonly captures = new CapturesStore();

  readonly updates: UpdatesStore | undefined;

  /** The notice for settings this build dropped, until it is dismissed. */
  readonly migration: MigrationNoticeStore | undefined;

  /** The Settings dialog's controller, and the settings the shell reads. */
  readonly settings: SettingsHub;

  /** What launch did with the saved workspace, for Start and the first-launch hint. */
  readonly start = new StartStore();

  /** Serial ports, when this window can reach them. */
  readonly deviceView: WorkbenchOptions["deviceView"];
  readonly serial: SerialClient | undefined;

  /** Session recordings, when this window keeps them. */
  readonly recordings: RecordingsClient | undefined;

  /** Files hosts send with `sz`, for every pane. */
  readonly zmodem: ZmodemHub | undefined;

  /** Attached persistent sessions, when this window can reach them. */
  readonly runtime: RuntimeClient | undefined;

  /** The tabs of persistent sessions: one live tab per key, and the window bars. */
  readonly runtimeTabs: RuntimeTabs;

  readonly preflight: PreflightClient | undefined;

  /** Each saved host's operating system, as its last check found it, for the host rows' marks. */
  readonly hostSystems: HostSystems;

  /** The agent client factory the tab strip reads an agent tab's live status through. */
  readonly agents: () => Promise<AgentsClient>;

  /** The guard of guarded hosts: the helper's status and its install. */
  readonly guard: () => Promise<GuardClient>;

  readonly dependencies: HostDependenciesClient | undefined;

  readonly installs: InstallClient | undefined;

  readonly platform: Platform;

  readonly #listeners = new Set<() => void>();

  #state: WindowState;

  readonly #toastListeners = new Set<(message: string) => void>();

  /** Toast messages raised before a view listened. */
  readonly #toastsHeld: string[] = [];

  #stopScheme: (() => void) | undefined;
  readonly #stopHostSystems: () => void;

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  getState = (): WindowState => this.#state;

  /** The key bindings in effect. A view reads them with `useKeymap` so it shows a change. */
  get keymap(): Keymap {
    return this.#state.keymap;
  }

  /** The saved bindings changed: build the keymap again. O(a + b). */
  #takeKeymap(text: string | undefined): void {
    const { keymap, problems } = loadKeymap(text, this.platform);
    for (const problem of problems) {
      console.warn(
        `ignoring key binding ${problem.binding} for ${problem.action}: ${problem.reason}`,
      );
    }
    this.setState({ ...this.#state, keymap });
  }

  /** Runs the action bound to a key event. Returns true when it handled the key. */
  handleKey(event: KeyboardEvent): boolean {
    const action = this.keymap.match(event);
    if (!action) {
      return false;
    }
    event.preventDefault();
    const result = this.commands.run(action);
    if (result.status === "unavailable") this.hosts.notify(result.reason);
    return true;
  }

  setPaletteOpen(open: boolean, scope: PaletteScope = "all"): void {
    if (this.#state.paletteOpen !== open || this.#state.paletteScope !== scope) {
      this.setState({ ...this.#state, paletteOpen: open, paletteScope: scope });
    }
  }

  /**
   * Hands the app-wide toast a message about the workspace, which shows
   * whatever form the sidebar has. Held until a view listens, the last
   * four, as the toast shows. O(l) listeners.
   */
  #toast(message: string): void {
    if (this.#toastListeners.size === 0) {
      this.#toastsHeld.push(message);
      this.#toastsHeld.splice(0, this.#toastsHeld.length - TOASTS_HELD);
      return;
    }
    for (const listener of this.#toastListeners) listener(message);
  }

  /** Shows `message` in the app-wide toast, as Settings does for a choice it saved. */
  toast(message: string): void {
    this.#toast(message);
  }

  /** Calls `listener` with each workspace message for the toast, held ones first. */
  onToast = (listener: (message: string) => void): (() => void) => {
    this.#toastListeners.add(listener);
    for (const message of this.#toastsHeld.splice(0)) listener(message);
    return () => {
      this.#toastListeners.delete(listener);
    };
  };

  /** Says why an open was refused. */
  say(opened: Opened): Opened {
    if (!opened.ok) this.#toast(opened.reason);
    return opened;
  }

  dispose(): void {
    this.chat.dispose();
    this.terminalInput.automaticInput.dispose();
    this.tabs.cancelClose();
    this.savedWorkspaces.dispose();
    this.terminalTools.dispose();
    this.windowLifecycle.dispose();
    this.#stopScheme?.();
    this.#stopHostSystems();
    this.inventory?.dispose();
    this.agentActivity.dispose();
    this.heldCalls.dispose();
    this.agentSessions?.dispose();
    this.tabNames.dispose();
    this.workspace.dispose();
    this.#listeners.clear();
  }

  activeController(): TerminalController | undefined {
    const tab = this.workspace.activeTab;
    return tab ? this.workspace.terminal(tab.focused) : undefined;
  }

  focusActivePane(): void {
    // Wait a frame: a split or new tab mounts its view first.
    requestAnimationFrame(() => this.focusShownPane());
  }

  /**
   * Focuses the active pane, or the view over it such as the editor, now:
   * for a view already in the page, as the palette's before it runs a
   * command, so a dialog that command opens has that view as its opener.
   */
  focusShownPane(): void {
    if (this.#cover?.()) return;
    this.activeController()?.focus();
  }

  #cover: (() => boolean) | undefined;

  /**
   * A view over the work area, such as the editor, takes the focus meant for
   * the terminal it covers: `focus` moves focus into it and says whether it
   * did. Returns the call that ends the cover.
   */
  coverWorkArea(focus: () => boolean): () => void {
    this.#cover = focus;
    return () => {
      if (this.#cover === focus) this.#cover = undefined;
    };
  }

  setState(state: WindowState): void {
    const before = this.#state.maximized;
    this.#state = state;
    if (before !== state.maximized) {
      this.tabs.syncWatched();
      this.terminalInput.maximizeChanged(before);
    }
    for (const listener of this.#listeners) listener();
  }
}
