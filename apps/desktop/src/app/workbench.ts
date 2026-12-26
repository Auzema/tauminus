// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { composing } from "@/design/focus.ts";
import {
  agentKeyId,
  agentsClient,
  type AgentsClient,
  type GuardClient,
  guardClient,
  type FilesClient,
  type HostLinkClient,
  type HostsView,
  type LifecycleClient,
  type HostDependenciesClient,
  type PreflightClient,
  type SessionSpec,
  type RecordingsClient,
  type SerialClient,
} from "@/ipc/index.ts";
import { type Keymap, type Platform, detectPlatform } from "@/features/keymap/keymap.ts";
import { loadKeymap } from "@/features/keymap/editing.ts";
import { looksFrom, type TerminalController } from "@/features/terminal/controller.ts";
import { ZmodemHub } from "@/features/terminal/zmodem.ts";
import { TabNames } from "@/features/workspace/tab-names.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import type { Workspace } from "@/features/workspace/workspace.ts";
import { type Opened } from "@/features/workspace/workspace.ts";
import { HostsStore } from "@/features/hosts/hosts-store.ts";
import { CloudMachinesStore } from "@/features/hosts/cloud-machines-store.ts";
import { AgentsStore } from "@/features/agents/agents-store.ts";
import { ObservedAgentsStore } from "@/features/agents/observed-store.ts";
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
import { SettingsHub } from "@/features/settings-dialog/hub.ts";
import { StartStore } from "@/features/start/start-store.ts";
import type { PaletteScope, WindowState, LocalOs, WorkbenchOptions } from "@/app/window-state.ts";
import { legacySidebar, WindowLayout } from "@/features/sidebar/window-layout.ts";
import { TabController } from "@/features/workspace/tab-controller.ts";
import { ObservedRuns } from "@/features/agents/observed-runs.ts";
import { NO_OBSERVED_AGENTS } from "@/ipc/observed-agents.ts";
import { PreviewController } from "@/features/preview/preview-controller.ts";
import { SavedWorkspaces } from "@/features/workspace/saved-workspaces.ts";
import { HostActions } from "@/features/hosts/host-actions.ts";
import { BroadcastInput } from "@/features/terminal/broadcast-input.ts";
import { TerminalTools } from "@/features/terminal/terminal-tools.ts";
import { WindowLifecycle } from "@/features/lifecycle/window-controller.ts";
import { DiffNoteDelivery } from "@/features/inspector/diff-note-delivery.ts";
import { InspectorRequests } from "@/features/inspector/inspector-requests.ts";
import { AgentActivityController } from "@/features/agents/activity-controller.ts";
import { AgentSleep } from "@/features/agents/agent-sleep.ts";
import { createWorkspace } from "@/features/workspace/create-workspace.ts";
import {
  enqueueToast,
  type ToastListener,
  type ToastNotice,
  type ToastOptions,
} from "@/design/toast-queue.ts";
import { AgentContext } from "@/features/agents/agent-context.ts";
import { SerialPicker } from "@/features/serial/picker.ts";

/** The system This computer runs, read from the webview's user agent. */
function localOsOf(userAgent: string): LocalOs {
  if (/\bMac OS X\b|\bMacintosh\b/u.test(userAgent)) return "macOS";
  if (/\bWindows\b/u.test(userAgent)) return "Windows";
  return "Linux";
}

/** The dependencies and shared view state of one desktop window. */
export class Workbench {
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
  /** Stops finished agents off screen after the chosen time (spec 10-R10). */
  readonly agentSleep: AgentSleep;
  readonly agentContext: AgentContext;
  readonly serialPicker: SerialPicker;

  constructor(options: WorkbenchOptions) {
    this.diffNotes = new DiffNoteDelivery(this, options);
    this.tabs = new TabController(this, options);
    this.preview = new PreviewController(this, options);
    this.savedWorkspaces = new SavedWorkspaces(this, options);
    this.hostActions = new HostActions(this);
    this.terminalInput = new BroadcastInput(this, options);
    this.terminalTools = new TerminalTools(this, options);
    this.windowLayout = new WindowLayout(this, options);
    this.windowLifecycle = new WindowLifecycle(this);
    this.agentActivity = new AgentActivityController(this);
    this.agentSleep = new AgentSleep(this);
    this.agentContext = new AgentContext(this);
    this.serialPicker = new SerialPicker();
    this.platform = detectPlatform(options.userAgent);
    this.hostSystems = new HostSystems(options.preflight, options.hostLinks);
    // Every inventory a check returns also tells the host rows its system.
    this.preflight = this.hostSystems.client;
    this.agents = options.agents ?? agentsClient;
    this.guard = options.guard ?? guardClient;
    this.dependencies = options.dependencies;
    this.hosts = new HostsStore(options.hosts);
    this.cloudMachines = options.cloudMachines
      ? new CloudMachinesStore(options.cloudMachines)
      : undefined;
    this.hostLinks = options.hostLinks;
    this.lifecycle = options.lifecycle;
    this.agentSessions = options.agentSessions
      ? new AgentsStore(options.agentSessions, options.initialLayoutClass)
      : undefined;
    this.agentSessions?.start();
    this.observedAgents = options.observedSessions
      ? new ObservedAgentsStore(options.observedSessions)
      : undefined;
    void this.observedAgents?.start();
    this.projects = new ProjectsStore(options.projects);
    this.avatars = new AvatarStore(options.projects);
    // Each list the backend sends drops the avatars of projects and paths
    // it no longer has. A list that failed shows Home only and keeps them.
    this.projects.subscribe(() => {
      const { status, projects } = this.projects.getSnapshot();
      if (status === "ready") this.avatars.retain(projects);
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
    this.#state = {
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
      quitTransfers: { kind: "ready", transfers: [] },
    };
    this.settings = new SettingsHub(
      options.settings,
      options.root,
      () => {
        this.#restyleTerminals(options);
        this.avatars.setEnabled(this.settings.showAvatars);
        this.windowLifecycle.syncWindowBehaviors();
      },
      (text) => this.#takeKeymap(text),
      (error) => this.hosts.notify(`Could not apply application zoom: ${String(error)}`),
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
          this.#restyleTerminals(options);
        }
      };
      scheme.addEventListener("change", onScheme);
      this.#stopScheme = () => scheme.removeEventListener("change", onScheme);
    }
    this.workspace = createWorkspace(this, options);
    this.#tellLooks(options);
    this.observedRuns = new ObservedRuns(
      options.observedAgents ?? this.observedAgents ?? NO_OBSERVED_AGENTS,
      this.workspace,
    );
    if (options.layout)
      this.workspace.usePaneRatios(
        options.layout,
        (why) => this.hosts.notify(`Pane sizes could not be stored or read: ${why}`),
        options.initialLayoutClass,
      );
    this.tabNames = new TabNames(this.workspace, (terminal) => {
      const spec = terminal.spec;
      if (spec.kind !== "plain-agent") return undefined;
      // A lost agent keeps its row, and its pane still names it.
      return spec.key && terminal.getStatus().kind !== "exited" ? agentKeyId(spec.key) : null;
    });
    this.agentActivity.watchSessions();
    this.workspace.subscribe(() => this.tabs.syncWatched());
    this.terminalTools.watchHistoryPolicy();
    // A closed pane leaves the broadcast. Read from the layout, which
    // changes before the pane is disposed. O(P) for P panes.
    this.workspace.subscribe(() => {
      const open = new Set(this.workspace.getSnapshot().tabs.flatMap((t) => paneIds(t.root)));
      const allTabs = this.workspace.getSharedSnapshot().tabs;
      this.terminalTools.retainHistory(allTabs);
      this.terminalInput.retain(open);
    });
    this.tabs.watchSelection();
    this.savedWorkspaces.watchStart();
    this.agentSleep.watch();
    registerCommands(this);
  }

  /** Every command, keyed by id; see `commands.ts`. */
  readonly commands = new CommandRegistry();
  /** Asks the Inspector to show a project's Files or Changes. */
  readonly inspectorRequests = new InspectorRequests();

  readonly workspace: Workspace<TerminalController, SessionSpec>;

  /** What each tab is called in the strip and the host tree. */
  readonly tabNames: TabNames<TerminalController, SessionSpec>;
  /** Agent runs found in ordinary terminals, matched to this window's panes. */
  readonly observedRuns: ObservedRuns;

  readonly hosts: HostsStore;
  readonly cloudMachines: CloudMachinesStore | undefined;

  readonly hostLinks: HostLinkClient | undefined;

  readonly lifecycle: LifecycleClient | undefined;

  /**
   * The agent sessions of every host, as the Agents region reads them; without
   * it the region is hidden. Distinct from `agents` below, the client factory
   * the tab strip reads a tab's live status through.
   */
  readonly agentSessions: AgentsStore | undefined;

  /**
   * Agent runs and badges the passive observer found in ordinary
   * terminals (ADR 0051): desktop-local and ephemeral.
   */
  readonly observedAgents: ObservedAgentsStore | undefined;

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

  readonly preflight: PreflightClient | undefined;

  /** Each saved host's operating system, as its last check found it, for the host rows' marks. */
  readonly hostSystems: HostSystems;

  /** The agent client factory the tab strip reads an agent tab's live status through. */
  readonly agents: () => Promise<AgentsClient>;

  /** The guard helper: its status on each host and its install. */
  readonly guard: () => Promise<GuardClient>;

  readonly dependencies: HostDependenciesClient | undefined;

  readonly platform: Platform;

  readonly #listeners = new Set<() => void>();

  #state: WindowState;

  readonly #toastListeners = new Set<ToastListener>();

  /** Toast messages raised before a view listened. */
  #toastsHeld: ToastNotice[] = [];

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

  /** Draws every terminal in the colours the page has now. */
  #restyleTerminals(options: WorkbenchOptions): void {
    this.workspace.forEachTerminal((terminal) => terminal.refreshTheme());
    this.#tellLooks(options);
  }

  /** A program may ask for the colours while no page is there to answer. */
  #tellLooks(options: WorkbenchOptions): void {
    options.terminalLooks?.(looksFrom(options.root)).catch((error: unknown) => {
      console.warn("the terminals keep the colours they had", error);
    });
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
    if (composing(event)) return false;
    const action = this.keymap.match(event);
    if (!action || this.commands.passesKey(action, event.target)) {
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

  /** Keep workspace notifications until a view listens. */
  toast(message: string, options?: ToastOptions): void {
    if (this.#toastListeners.size === 0) {
      this.#toastsHeld = enqueueToast(this.#toastsHeld, { ...options, message });
      return;
    }
    for (const listener of this.#toastListeners) listener(message, options);
  }

  /** Calls `listener` with each workspace message for the toast, held ones first. */
  onToast = (listener: ToastListener): (() => void) => {
    this.#toastListeners.add(listener);
    for (const { message, ...options } of this.#toastsHeld.splice(0)) listener(message, options);
    return () => {
      this.#toastListeners.delete(listener);
    };
  };

  /** Says why an open was refused. */
  say(opened: Opened): Opened {
    if (!opened.ok) this.toast(opened.reason, { kind: "error" });
    return opened;
  }

  dispose(): void {
    this.terminalInput.automaticInput.dispose();
    this.savedWorkspaces.dispose();
    this.terminalTools.dispose();
    this.windowLifecycle.dispose();
    this.#stopScheme?.();
    this.#stopHostSystems();
    this.agentActivity.dispose();
    this.agentSleep.dispose();
    this.agentSessions?.dispose();
    this.observedAgents?.stop();
    this.tabNames.dispose();
    this.observedRuns.dispose();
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

  /** Whether a view, such as the editor, covers the work area and its panes now. */
  workAreaCovered(): boolean {
    return this.#cover !== undefined;
  }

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
