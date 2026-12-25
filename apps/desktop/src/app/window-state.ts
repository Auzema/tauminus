// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { TaskCheckoutSelection } from "@/ipc/projects.ts";
import type { PathSource } from "@/features/complete/path-suggestions.ts";
import type { CloudMachinesClient } from "@/ipc/cloud-machines.ts";
import type { ObservedSessionsClient } from "@/ipc/sessions.ts";
import type {
  AgentKeyView,
  AgentsClient,
  DiffNotesClient,
  GuardClient,
  FilesClient,
  ForwardsClient,
  CommandOutputsClient,
  FullOutputSpec,
  HistoryClient,
  HostLinkClient,
  HostsClient,
  LayoutClient,
  LifecycleClient,
  LifecycleStatus,
  LinkOpener,
  LinkView,
  ProjectView,
  ProjectsClient,
  RecentsClient,
  HostDependenciesClient,
  PreflightClient,
  PreviewClient,
  SessionClient,
  RecordingsClient,
  SerialClient,
  SnippetsClient,
  SyncClient,
  TriggersClient,
  UpdatesClient,
  ClipboardGateClient,
  TextClipboard,
  VaultClient,
  SettingsClient,
  TerminalLooks,
} from "@/ipc/index.ts";
import type { ProjectAgentTarget } from "@/features/inspector/diff-note-delivery.ts";
import type { Keymap } from "@/features/keymap/keymap.ts";
import type { MenuAnchor } from "@/design/Menu.tsx";
import type { LocalDeviceViewClient } from "@/ipc/device-view.ts";
import type { ZmodemClient } from "@/ipc/zmodem.ts";
import type { ObservedAgentSource } from "@/ipc/observed-agents.ts";
import type { MakeRunner } from "@/features/terminal/find-session.ts";
import type { RendererPreference } from "@/features/terminal/renderer.ts";
import type { CloseImpact } from "@/features/workspace/close-tab.ts";
import type { PaneId } from "@/features/workspace/layout.ts";
import type { AddHostMode } from "@/features/hosts/add-host.ts";
import type { SidebarLayout } from "@/features/sidebar/sidebar-layout.ts";
import type { FrameMode } from "@/app/frame.ts";
import type {
  EffectiveCloseBehavior,
  MinimizeBehavior,
} from "@/features/settings-dialog/readers.ts";
import type { QuitTransfersState } from "@/features/lifecycle/quit-impact.ts";

export type PaletteScope = "all" | "projects";

/** Explicit user answer to the close-tab / close-pane dialog. */
export type CloseChoice = "cancel" | "close";

export type WorkspaceAction = "save" | "open" | "delete" | "retained";

export interface SnippetTarget {
  project?: string | undefined;
  serialPort?: string | undefined;
  pane: PaneId;
  host: string | null;
  label: string;
  session: string | undefined;
}

export interface WindowState {
  /**
   * Host tools, at `host` or This computer. `edit` opens the host's edit
   * form; `group` opens the group form, a group's id or `null` for a new one.
   */
  hostTools?:
    | {
        host: string | null;
        edit: boolean;
        group?: string | null;
        section?: "SFTP" | "Keys & vaults" | "Tunnels" | "Terminal tools";
        snippet?: { id: string; target: SnippetTarget };
        terminalTab?: "History" | "Session logs";
        vaultTab?: "Identities" | "Known hosts";
        tunnelProject?: string;
        queueExpanded?: boolean;
      }
    | undefined;
  /** The saved host whose delete question is open (spec 4.1-R6). */
  deletingHost?: string | undefined;
  /** The guard helper dialog, on this saved host: Install helper or Update helper. */
  guardHelper?: string | undefined;
  workspaceAction?: WorkspaceAction | undefined;
  restorePath?: { project: ProjectView; pane: PaneId } | undefined;
  needsInputOpen: boolean;
  notificationTarget?: AgentKeyView;
  paletteOpen: boolean;
  paletteScope: PaletteScope;
  tabLauncher: TabLauncher | undefined;
  launcherWorktree?: ProjectView | undefined;
  /** The sidebar's form and the tree's width, saved per device in `state.db`. */
  sidebar: SidebarLayout;
  /** The Inspector's width, saved per device in `state.db`. */
  inspectorWidth: number;
  deviceViewOpen?: boolean;
  capturesOpen: boolean;
  /** A command's full output, shown over the window (ADR 0048). */
  outputViewer?: { output: FullOutputSpec; title: string } | undefined;
  /** The layout the frame is in; a narrow window shows the rail and the tree as a sheet. */
  frameMode: FrameMode;
  /** Whether the narrow window's tree sheet is open. Never saved. */
  navSheet: boolean;
  /** The rail or palette opened Add host. Never saved. */
  addingHost: boolean;
  /** The mode that Add host opens in, as `addHost` asked. Never saved. */
  addHostMode: AddHostMode;
  /**
   * Bumped when the tree should take the keyboard as it shows, such as
   * after Pin on a rail flyout whose button went away. Never saved.
   */
  treeFocus: number;
  /**
   * The project picked in the host tree that has no tab to show; unset,
   * the active tab's project is the selected one. Never saved.
   */
  pickedProject: string | undefined;
  /**
   * The saved host whose tabs with no project all closed, so its strip
   * stays empty and New tab connects to it. `label` is the host's name as
   * its panes knew it. Never saved.
   */
  pickedHost: { readonly id: string; readonly label: string | undefined } | undefined;
  /**
   * The tab, or the one pane of it, whose close waits for the user's
   * answer, with what it would end.
   */
  closing:
    | {
        readonly tabId: string;
        readonly paneId?: PaneId;
        /** Other tabs the same answer closes, as Close other tabs asks once for all. */
        readonly also?: readonly string[];
        readonly impact: CloseImpact;
      }
    | undefined;
  /** The tab whose focused pane fills the work area; its layout is kept. */
  maximized: string | undefined;
  /** The tab whose Session info shows. */
  sessionInfo: string | undefined;
  /** The tab whose Share session dialog shows. */
  sharing: string | undefined;
  /** Projects whose open file sits behind their terminal tabs, its file tab not selected. */
  filesBehind: ReadonlySet<string>;
  /**
   * Per project, the files kept as tabs, in strip order, and the one preview
   * tab, which the next file opened replaces until it is edited or kept.
   */
  fileTabs: ReadonlyMap<string, FileTabs>;
  agentContext?:
    | {
        project: string;
        title: string;
        payload: string;
        targets: readonly ProjectAgentTarget[];
        upload?: { host: string | null; root: string };
      }
    | undefined;
  /**
   * The key bindings in effect: the defaults with the overrides saved in
   * the settings store. A new object after each change, so a view that
   * shows a key reads it again.
   */
  keymap: Keymap;
  /** Whether the Quit confirmation overlay is open. */
  quitDialogOpen: boolean;
  /** Whether the OS window is maximized. */
  windowMaximized: boolean;
  /** System tray availability reported by the backend. */
  lifecycleStatus: LifecycleStatus;
  /** Effective Close button behaviour in effect right now. */
  closeBehavior: EffectiveCloseBehavior;
  /** Effective Minimize button behaviour in effect right now. */
  minimizeBehavior: MinimizeBehavior;
  /** Latest host link statuses by host id. */
  hostLinks: ReadonlyMap<string, LinkView>;
  /** Current transfer lookup state while the Quit dialog is open. */
  quitTransfers: QuitTransfersState;
}

/** Where New tab opens, as the launcher's head shows it (spec 7.2). */
export interface LaunchPlace {
  /** The host's name: This computer, or a saved host's label. */
  readonly host: string;
  /** The saved host; null for This computer. */
  readonly hostId: string | null;
  /** The folder a terminal opens in; undefined for a host's tabs with no project. */
  readonly path: string | undefined;
  /** Why nothing opens there, such as "web is deleted"; undefined when it can. */
  readonly unavailable: string | undefined;
}

export interface TabLauncher {
  readonly taskCheckout?: TaskCheckoutSelection;
  readonly worktreeUnavailable?: string;
  readonly at: MenuAnchor;
  readonly target: NewTabTarget;
  readonly menuId: string | undefined;
  readonly fromStrip: boolean;
}

/** The system This computer runs, for its mark in the host tree. */
export type LocalOs = "macOS" | "Windows" | "Linux";

/** Where New tab opens: a project, a host's tabs with no project, or This computer. */
export type NewTabTarget =
  | { kind: "project"; project: ProjectView }
  | { kind: "host"; hostId: string; hostLabel: string | undefined }
  | { kind: "local" };

export interface WorkbenchOptions {
  listCompletionDirectory?: PathSource["list"];
  cloudMachines?: CloudMachinesClient | undefined;
  diffNotes?: DiffNotesClient | undefined;
  gateUserSend?: AgentsClient["gateUserSend"];
  gateInput?: AgentsClient["gateInput"];
  agents?: () => Promise<AgentsClient>;
  guard?: () => Promise<GuardClient>;
  preflight?: PreflightClient | undefined;
  dependencies?: HostDependenciesClient | undefined;
  sessions: SessionClient;
  /** Hears the terminals' colours, at the start and at every change. */
  terminalLooks?: ((looks: TerminalLooks) => Promise<void>) | undefined;
  hosts: HostsClient;
  hostLinks?: HostLinkClient;
  /** The agent sessions store's client; without it the Agents region is hidden. */
  agentSessions?: AgentsClient;
  /** The passive observer's client (ADR 0051); without it every pane keeps the legacy path. */
  observedSessions?: ObservedSessionsClient;
  /**
   * The observed runs the views read, in place of the observer's store:
   * tests and the `e2e` replay. Without it the views read the store, and
   * nothing without that either.
   */
  observedAgents?: ObservedAgentSource;
  vault: VaultClient;
  links?: LinkOpener;
  userAgent: string;
  storage: Storage | undefined;
  root: HTMLElement;
  clipboard: TextClipboard | undefined;
  /** Backend-enforced OSC 52 clipboard policy gate. */
  clipboardGate?: ClipboardGateClient | undefined;
  /** Where commands are recorded; none keeps no history. */
  history?: HistoryClient;
  /** Commands' full output, kept with the history; none keeps none. */
  commandOutputs?: CommandOutputsClient;
  /** The projects; without them a new local terminal takes its tab's project as it is. */
  projects?: ProjectsClient;
  /** The device layout; without it the host tree's open branches are not kept. */
  layout?: LayoutClient;
  initialLayoutClass?: "desktop" | "phone";
  /** Window lifecycle and system tray; without it Close/Quit run in-page only. */
  lifecycle?: LifecycleClient;
  forwards?: ForwardsClient;
  preview?: PreviewClient;
  files?: FilesClient;
  snippets?: SnippetsClient;
  sync?: SyncClient;
  triggers?: TriggersClient;
  deviceView?: LocalDeviceViewClient;
  serial?: SerialClient;
  recordings?: RecordingsClient;
  zmodem?: ZmodemClient;
  renderer?: RendererPreference;
  /** Where each terminal's Find searches; a worker per pane without it. */
  findRunner?: MakeRunner;
  /** New versions; none never looks. */
  updates?: UpdatesClient;
  /** The settings store; without it Settings is unavailable and the appearance stays as it is. */
  settings?: SettingsClient;
  /** The recent projects; without them Start lists none and nothing is noted. */
  recents?: RecentsClient;
}

/** A project's file tabs: kept ones in strip order, then the preview. */
interface FileTabs {
  readonly kept: readonly string[];
  readonly preview?: string | undefined;
}
