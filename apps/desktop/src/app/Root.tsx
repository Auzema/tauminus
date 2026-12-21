// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { LanguageContext, useUiText } from "@/design/language.ts";
import {
  lazy,
  Suspense,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { EditorPane } from "@/features/editor/EditorPane.tsx";
import type { EditorStore } from "@/features/editor/editor-store.ts";
import { projectFileActions } from "@/features/editor/project-file-actions.ts";
import { GitDiffTab } from "@/features/inspector/GitDiffTab.tsx";
import { WebPreview } from "@/features/preview/WebPreview.tsx";
import { CapturesPanel } from "@/features/triggers/CapturesPanel.tsx";
import { Inspector } from "@/features/inspector/Inspector.tsx";
import type { InspectorStore } from "@/features/inspector/inspector-store.ts";

import { Button } from "@/design/Button.tsx";
import { type MenuEntry } from "@/design/Menu.tsx";
import {
  CommandKey,
  Power,
  Preferences,
  Server,
  Settings,
  StartScreen,
  TerminalMark,
  TerminalTab,
  Wrench,
} from "@/design/icons.tsx";
import { SIDEBAR_ROW } from "@/features/sidebar/sidebar-style.ts";
import { composing, focusFellBack, layerOpen, useFieldFocus } from "@/design/focus.ts";
import { AutoInputReport } from "@/features/terminal/AutoInputReport.tsx";
import { PasteConfirmDialog } from "@/features/terminal/PasteConfirmDialog.tsx";
import { ToastProvider, useToast } from "@/design/Toast.tsx";
import { TooltipLayer } from "@/design/Tooltip.tsx";
import { AddHostDialog } from "@/features/hosts/AddHostDialog.tsx";
import { DeleteHostQuestion } from "@/features/hosts/DeleteHostDialog.tsx";
import { HostGuardHelperDialog, loginWatch } from "@/features/hosts/GuardHelper.tsx";
import { WorkStatus } from "@/features/files/WorkStatus.tsx";
import { HostToolsDialog } from "@/features/hosts/HostToolsDialog.tsx";
import { TaskWorktreesDialog } from "@/features/hosts/TaskWorktreesDialog.tsx";
import { HostsPanel } from "@/features/hosts/HostsPanel.tsx";
import {
  AGENTS_DEFAULT,
  AGENTS_MAX,
  AGENTS_MIN,
  AgentsRegion,
  dragShare,
  keyShare,
} from "@/features/agents/AgentsRegion.tsx";
import { connectionOf } from "@/features/hosts/host-status.ts";
import { isProd, messageOf } from "@/features/hosts/hosts-store.ts";
import { type Action, displayChord } from "@/features/keymap/keymap.ts";
import { SettingsMount } from "@/features/settings-dialog/controller.tsx";
import { FirstLaunchHint } from "@/features/start/FirstLaunchHint.tsx";
import { MigrationBanner } from "./MigrationBanner.tsx";
import { StartScreen as Start } from "@/features/start/StartScreen.tsx";
import { Rail } from "@/features/sidebar/Rail.tsx";
import { type PaneId, paneIds } from "@/features/workspace/layout.ts";
import { PaneTree } from "@/features/workspace/PaneTree.tsx";
import type { Tab } from "@/features/workspace/workspace.ts";
import { ProjectDialog } from "@/features/hosts/ProjectDialog.tsx";
import { SplitBanner, WindowBar } from "@/features/workspace/WindowBar.tsx";
import { NamedWorkspaceDialog } from "@/features/workspace/NamedWorkspaceDialog.tsx";
import { TabDialogs } from "@/features/workspace/TabDialogs.tsx";
import { ShareStatus } from "@/features/workspace/ShareDialog.tsx";
import { SendNotesDialog } from "@/features/inspector/SendNotesDialog.tsx";
import { AgentUploadDialog } from "@/features/agents/AgentUploadDialog.tsx";
import { type FileTabsView, TabStrip } from "@/features/workspace/TabStrip.tsx";
import { QuitDialog } from "@/features/lifecycle/QuitDialog.tsx";
import { computeQuitImpact } from "@/features/lifecycle/quit-impact.ts";
import { UpdateStatusMark } from "@/features/updates/UpdateStatusMark.tsx";
import type { HostView, ProjectView } from "@/ipc/index.ts";

import { Palette } from "./Palette.tsx";
import { WindowControls } from "./WindowControls.tsx";
import { useKeymap } from "./use-keymap.ts";
import { useFrame } from "./Frame.tsx";
import { phoneLayout, watchPhoneLayout } from "./phone-layout.ts";
import type { PhoneTab } from "./PhoneFrame.tsx";
import { ResponsiveFrame } from "./ResponsiveFrame.tsx";
import { statusHostOf } from "./frame.ts";
import { useBranch } from "./use-branch.ts";
import { type Workbench } from "@/app/workbench.ts";
import { paneProjectPath, sessionHost } from "@/features/workspace/session-place.ts";
import { NeedsInputButton } from "@/features/agents/NeedsInput.tsx";
import { ConnectionCounts } from "@/features/hosts/ConnectionCounts.tsx";

const DeviceViewDialog = lazy(async () => ({
  default: (await import("@/features/mobile/DeviceViewDialog.tsx")).DeviceViewDialog,
}));

const SerialPortDialog = lazy(async () => ({
  default: (await import("@/features/serial/SerialPortDialog.tsx")).SerialPortDialog,
}));

const OutputViewer = lazy(async () => ({
  default: (await import("@/features/command-output/OutputViewer.tsx")).OutputViewer,
}));

/**
 * The window's content: the frame, its sidebar, the tab bar and panes in the
 * work area, the palette and the feature dialogs. The shell and every terminal
 * live outside React, so mounting this twice, as StrictMode does, opens and
 * closes no session.
 */
interface RootProps {
  shell: Workbench;
  inspector?: InspectorStore;
  editor?: EditorStore;
}

export function Root(props: RootProps) {
  useFieldFocus();
  const settings = props.shell.settings;
  const subscribe = useCallback((changed: () => void) => settings.onAppChange(changed), [settings]);
  const language = useSyncExternalStore(subscribe, () => settings.language);
  return (
    <LanguageContext value={language}>
      <WorkbenchView {...props} />
    </LanguageContext>
  );
}

function WorkbenchView({ shell, inspector, editor }: RootProps) {
  const t = useUiText();
  const { workspace } = shell;
  const serialOpen = useSyncExternalStore(
    shell.serialPicker.subscribe,
    shell.serialPicker.getSnapshot,
  );
  const [phoneTab, setPhoneTab] = useState<PhoneTab>("Terminal");
  const showWorkspace = () => {
    shell.tabs.closeTabLauncher(false);
    setPhoneTab("Terminal");
    shell.windowLayout.setNavSheet(false);
    shell.savedWorkspaces.closeStart(false);
    shell.focusActivePane();
  };
  const phone = useSyncExternalStore(watchPhoneLayout, phoneLayout);
  const inspectorRequest = useSyncExternalStore(
    shell.inspectorRequests.subscribe,
    shell.inspectorRequests.getSnapshot,
  );
  const { tabs, activeTabId } = useSyncExternalStore(workspace.subscribe, workspace.getSnapshot);
  const active = tabs.find((tab) => tab.id === activeTabId);
  const agentSnapshot = useSyncExternalStore(
    active?.diff ? (shell.agentSessions?.subscribe ?? noSubscribe) : noSubscribe,
    () => (active?.diff ? shell.agentSessions?.getSnapshot() : undefined),
  );
  const focusedController = active ? workspace.terminal(active.focused) : undefined;
  // The compiler owns memoization; subscribing does not create or close a terminal.
  const subscribeFocused = (listener: () => void) =>
    focusedController?.subscribe(listener) ?? (() => {});
  const clipboardSkipped = useSyncExternalStore(subscribeFocused, () =>
    focusedController?.getClipboardSkipped(),
  );
  const clipboardBlocked = useSyncExternalStore(subscribeFocused, () =>
    focusedController?.getClipboardBlocked(),
  );
  // The compiler caches a call on `workspace` that no hook reads, so the focused pane is read through the store.
  const focusedSpec = useSyncExternalStore(workspace.subscribe, () => workspace.focusedSpec());
  const {
    sidebar,
    restorePath,
    launcherWorktree,
    inspectorWidth,
    capturesOpen,
    addingHost,
    addHostMode,
    navSheet,
    maximized,
    pickedProject,
    pickedHost,
    workspaceAction,
    hostTools,
    guardHelper,
    agentContext,
    quitDialogOpen,
    quitTransfers,
    hostLinks,
    lastConfirmedRuntimes,
    windowMaximized,
    deviceViewOpen,
    outputViewer,
    lifecycleStatus,
    closeBehavior,
    minimizeBehavior,
  } = useSyncExternalStore(shell.subscribe, shell.getState);
  const forwardsSnapshot = useSyncExternalStore(shell.forwards?.subscribe ?? noSubscribe, () =>
    shell.windowLifecycle.watchingImpact ? shell.forwards?.getSnapshot() : undefined,
  );
  const inventorySnapshot = useSyncExternalStore(shell.inventory?.subscribe ?? noSubscribe, () =>
    shell.windowLifecycle.watchingImpact ? shell.inventory?.getSnapshot() : undefined,
  );
  const projects = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const startOpen = useSyncExternalStore(
    shell.start.subscribe,
    () => shell.start.getSnapshot().open,
  );
  const picked = projects.projects.find((p) => p.id === pickedProject);
  const place = active && shell.tabs.tabPlace(active);
  // The project the Inspector shows, and whose open file covers the work area.
  const project = picked ?? projects.projects.find((p) => p.id === place?.project);
  const editing = useSyncExternalStore(
    editor?.subscribe ?? noSubscribe,
    () => project !== undefined && editor?.getSnapshot().docs.has(project.id) === true,
  );
  const fileDoc = useSyncExternalStore(editor?.subscribe ?? noSubscribe, () =>
    project === undefined ? undefined : editor?.getSnapshot().docs.get(project.id),
  );
  const filesBehind = useSyncExternalStore(shell.subscribe, () => shell.getState().filesBehind);
  const keptFiles = useSyncExternalStore(shell.subscribe, () => shell.getState().fileTabs);
  const viewKey =
    active?.diff || active?.kind === "preview"
      ? JSON.stringify([active.id, active.diff?.revision ?? active.previewRevision])
      : undefined;
  const [fileOverView, setFileOverView] = useState<string>();
  if (fileOverView && fileOverView !== viewKey) setFileOverView(undefined);
  const openFromTab = useCallback(
    (path: string) => {
      if (!project || !editor || !inspector) return;
      const current = () => {
        const shown = shell.tabs.selectedProject();
        return (
          shown?.id === project.id &&
          shown.host === project.host &&
          shown.path === project.path &&
          shell.workspace.activeTab?.id === activeTabId &&
          shell.tabs.openFiles(project.id).includes(path)
        );
      };
      void editor
        .openTab(project.id, path, async () => {
          const context = await inspector.client.context(project.id);
          if (!current()) return undefined;
          const files = projectFileActions(shell, { project, client: inspector.client, context });
          return files.editorRequest(editor, path);
        })
        .catch((error: unknown) => {
          if (current()) shell.toast(messageOf(error), { kind: "error" });
        });
    },
    [project, editor, inspector, shell, activeTabId],
  );
  // On phones the project editor lives in More > Files. A diff can still open its file here.
  // On the desktop a picked terminal tab sends the file behind it, until its file tab is picked.
  const behind =
    !phone && activeTabId !== undefined && project !== undefined && filesBehind.has(project.id);
  const suspended = (viewKey === undefined ? phone : fileOverView !== viewKey) || behind;
  const showFile = () => {
    setFileOverView(viewKey);
    if (project) shell.tabs.setFileBehind(project.id, false);
  };
  /** The shown project's file tabs: the kept ones, then the preview. */
  const fileTabsView = (projectId: string, store: EditorStore): FileTabsView | undefined => {
    const { kept, preview } = keptFiles.get(projectId) ?? { kept: [] };
    const open = fileDoc?.path;
    const tab = (path: string, isPreview: boolean) => ({
      path,
      preview: isPreview,
      dirty: path === open && fileDoc?.dirty === true,
      selected: path === open && !suspended,
    });
    const strip = [
      ...kept.map((path) => tab(path, false)),
      ...(preview !== undefined && !kept.includes(preview) ? [tab(preview, true)] : []),
    ];
    if (!strip.length) return undefined;
    return {
      tabs: strip,
      onShow: (path) => {
        showFile();
        openFromTab(path);
        if (path === open) shell.focusActivePane();
      },
      onHide: () => {
        store.cancelTabOpen(projectId);
        shell.tabs.setFileBehind(projectId, true);
      },
      onKeep: (path) => shell.tabs.fileTab(projectId, path, "keep"),
      onClose: (path) => {
        if (path !== open) {
          shell.tabs.fileTab(projectId, path, "drop");
          return;
        }
        // Unsaved edits ask in the editor, so it shows first. Once closed, the tab goes.
        showFile();
        void store.close(projectId);
      },
    };
  };
  const projectId = project?.id;
  useLayoutEffect(() => {
    if (projectId && editor && !phone) return () => editor.cancelTabOpen(projectId);
    return undefined;
  }, [projectId, editor, phone]);
  const openPath = fileDoc?.path;
  const keepIt =
    fileDoc !== undefined && (fileDoc.keepTab || fileDoc.dirty || fileDoc.savedAt !== undefined);
  useEffect(() => {
    if (projectId && openPath !== undefined)
      shell.tabs.fileTab(projectId, openPath, keepIt ? "keep" : "preview");
  }, [projectId, openPath, keepIt, shell]);
  // A file closed, by its tab or by the editor, leaves the strip; one replaced
  // by another file stays as a tab.
  const lastDoc = useRef({ project: projectId, path: openPath });
  useEffect(() => {
    const before = lastDoc.current;
    lastDoc.current = { project: projectId, path: openPath };
    if (projectId && before.project === projectId && before.path && openPath === undefined) {
      const index = shell.tabs.openFiles(projectId).indexOf(before.path);
      shell.tabs.fileTab(projectId, before.path, "drop");
      // Without a terminal to return to, select the nearest remaining file tab.
      if (!phone && activeTabId === undefined && index >= 0) {
        const remaining = shell.tabs.openFiles(projectId);
        const next = remaining[Math.min(index, remaining.length - 1)];
        if (next !== undefined) openFromTab(next);
      }
    }
  }, [projectId, openPath, shell, phone, activeTabId, openFromTab]);
  // Selecting a session in the same project, including its first terminal,
  // sends the open file behind the tabs. A diff or preview tab covers
  // the file by itself, so going there and back leaves the file in front, as
  // the tab that was selected. Each project keeps whether its file was in front.
  const shownTab = useRef({ id: activeTabId, project: projectId, view: viewKey });
  useEffect(() => {
    const before = shownTab.current;
    shownTab.current = { id: activeTabId, project: projectId, view: viewKey };
    if (
      before.id !== activeTabId &&
      activeTabId !== undefined &&
      before.project === projectId &&
      before.view === undefined &&
      viewKey === undefined &&
      projectId
    )
      shell.tabs.setFileBehind(projectId, true);
  }, [activeTabId, projectId, viewKey, shell, shownTab]);
  const diffProject = active?.diff
    ? projects.projects.find((p) => p.id === active.project)
    : undefined;
  // Typing and clicking keep an open vault from locking. Capture phase: the
  // terminal handles its keys before they would bubble here.
  useEffect(() => {
    const onActivity = () => shell.vault.activity();
    // The vault may have locked itself while the window was in the background.
    const onFocus = () => {
      shell.vault.refresh().catch((error: unknown) => console.warn("vault status failed", error));
    };
    onFocus();
    window.addEventListener("keydown", onActivity, true);
    window.addEventListener("pointerdown", onActivity, true);
    window.addEventListener("focus", onFocus);
    return () => {
      window.removeEventListener("keydown", onActivity, true);
      window.removeEventListener("pointerdown", onActivity, true);
      window.removeEventListener("focus", onFocus);
    };
  }, [shell]);

  // Shortcuts that arrive while focus is outside a terminal, such as on the tab bar.
  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      // A dialog, sheet, menu or listbox from the design primitives owns the keyboard.
      if (
        !event.defaultPrevented &&
        !shell.getState().paletteOpen &&
        !shell.serialPicker.getSnapshot()
      ) {
        if (!layerOpen()) shell.handleKey(event);
        else if (event.target instanceof Element && event.target.closest(".tm-set")) {
          // The Settings zoom control also follows remapped shortcuts. Other layers own their keys.
          const action = shell.keymap.match(event);
          if (
            action === "terminal.zoomIn" ||
            action === "terminal.zoomOut" ||
            action === "terminal.zoomReset"
          ) {
            shell.handleKey(event);
          }
        }
      }
      // Never let the webview apply a second, untracked zoom when a shortcut
      // is unbound or suppressed by a text field or a modal.
      if (
        !event.defaultPrevented &&
        !composing(event) &&
        !event.altKey &&
        (shell.platform === "mac"
          ? event.metaKey && !event.ctrlKey
          : event.ctrlKey && !event.metaKey) &&
        (["+", "=", "-", "0"].includes(event.key) ||
          ["Equal", "Minus", "Digit0", "NumpadAdd", "NumpadSubtract", "Numpad0"].includes(
            event.code,
          ))
      ) {
        event.preventDefault();
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [shell]);

  const hostSnapshot = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const vault = useSyncExternalStore(shell.vault.subscribe, shell.vault.getSnapshot);
  // The production cue follows the host list: the focused pane's saved host
  // carries the prod tag (ADR 0006, D30). O(H).
  const session = sessionHost(focusedSpec);
  const focusedHost = active?.kind === "preview" ? active.host : session?.id;
  const currentHost = hostSnapshot.view.hosts.find((h) => h.id === focusedHost);
  const workspaceHost = project ? project.host : place ? place.host : pickedHost?.id;
  const workspaceHostLabel =
    workspaceHost === null
      ? "This computer"
      : (hostSnapshot.view.hosts.find((h) => h.id === workspaceHost)?.label ??
        (place?.host === workspaceHost ? place?.hostLabel : undefined) ??
        (pickedHost?.id === workspaceHost ? pickedHost?.label : undefined) ??
        (workspaceHost ? "Saved host" : undefined));
  // The work area can show a project file or a preview instead of the focused pane.
  // In a split the pane can have its own project, even on the same host as the tab.
  const showingFile = editing && !suspended;
  const showsProject =
    showingFile || active?.kind === "diff" || active?.kind === "preview" || !active;
  const paneHost =
    focusedSpec?.kind === "local" ||
    (focusedSpec?.kind === "plain-agent" && focusedSpec.hostId === null)
      ? null
      : session?.id;
  const statusProject = showsProject
    ? project
    : focusedSpec && "project" in focusedSpec && focusedSpec.project
      ? projects.projects.find((p) => p.id === focusedSpec.project && p.host === paneHost)
      : project?.host === paneHost
        ? project
        : undefined;
  const statusBranch = useBranch(shell.projects, statusProject);
  const status =
    showsProject && workspaceHostLabel
      ? {
          kind: "view" as const,
          name:
            active?.kind === "preview" && !showingFile
              ? `Web preview on ${workspaceHostLabel}`
              : workspaceHostLabel,
        }
      : statusHostOf(focusedSpec);
  const prod = currentHost !== undefined && isProd(currentHost);
  // Each pane names its own project in the paste question: a split can
  // hold panes of other projects. O(P) per pane that renders.
  const projectOf = (pane: PaneId) =>
    active ? paneProjectPath(workspace.terminal(pane)?.spec, active, projects.projects) : undefined;
  const retained = useSyncExternalStore(workspace.subscribe, workspace.getRetainedTerminals);
  const shutdownImpact = computeQuitImpact({
    tabs,
    retained,
    specOf: (paneId) => workspace.terminal(paneId)?.spec,
    hosts: hostSnapshot.view.hosts,
    links: hostLinks,
    inventory: inventorySnapshot ?? new Map(),
    lastConfirmed: lastConfirmedRuntimes,
    activeForwards: forwardsSnapshot
      ? Array.from(forwardsSnapshot.running.values()).filter((f) => f.port !== null).length
      : 0,
    transfers: quitTransfers,
  });
  const watchRestartImpact = useCallback(() => shell.windowLifecycle.watchQuitImpact(), [shell]);

  const sshHosts = useMemo(
    () =>
      hostSnapshot.view.hosts
        .filter((h) => h.protocol === "ssh")
        .map((h) => ({ id: h.id, name: h.label })),
    [hostSnapshot.view.hosts],
  );
  const settingsHosts = useMemo(
    () =>
      hostSnapshot.view.hosts.map((h) => ({
        id: h.id,
        name: h.label,
        ssh: h.protocol === "ssh",
        online: connectionOf(hostLinks.get(h.id))?.kind === "connected",
        endpoint: JSON.stringify([h.protocol, h.target]),
        prod: isProd(h),
      })),
    [hostSnapshot.view.hosts, hostLinks],
  );

  const keymap = useKeymap(shell);
  const chord = (action: Action) => {
    const first = keymap.chords(action)[0];
    return first ? displayChord(first, shell.platform) : "";
  };

  // Built each render: an entry's availability is read when it is built.
  const menu: MenuEntry[] = [
    appEntry(shell, "app.startScreen", <StartScreen />, t),
    appEntry(shell, "app.settings", <Settings />, t),
    "sep",
    appEntry(shell, "app.quit", <Power />, t),
  ];

  return (
    <ToastProvider>
      <ResponsiveFrame
        platform={shell.platform === "mac" ? "mac" : "other"}
        phoneTab={phoneTab}
        setPhoneTab={setPhoneTab}
        project={project}
        store={inspector}
        editor={editor}
        git={inspector?.git}
        shell={shell}
        statusProject={startOpen ? undefined : statusProject?.name}
        statusBranch={startOpen ? undefined : statusBranch}
        status={status}
        statusExtra={
          <>
            {shell.updates && (
              <UpdateStatusMark
                store={shell.updates}
                onOpenUpdates={() => shell.settings.open({ group: "updates" })}
              />
            )}
            <ShareStatus shell={shell} />
            <WorkStatus shell={shell} />
            <ConnectionCounts client={shell.hostLinks} hosts={sshHosts} />
            <NeedsInputButton shell={shell} phone={phone} />
            {clipboardSkipped && (
              <output>
                Skipped {clipboardSkipped.count} older clipboard
                {clipboardSkipped.count === 1 ? "write" : "writes"}
              </output>
            )}
            {clipboardBlocked && focusedController ? (
              <span
                data-testid="clipboard-blocked"
                className="flex items-center gap-2 text-[11px] text-muted"
              >
                <span>Clipboard write blocked</span>
                <button
                  type="button"
                  className="underline decoration-line-strong underline-offset-2 hover:text-foreground"
                  onClick={() => {
                    void focusedController
                      .allowClipboard("session")
                      .catch((error: unknown) => shell.toast(messageOf(error), { kind: "error" }));
                  }}
                >
                  Allow for this session
                </button>
                {clipboardBlocked.hostId !== null ? (
                  <button
                    type="button"
                    className="underline decoration-line-strong underline-offset-2 hover:text-foreground"
                    onClick={() => {
                      void focusedController
                        .allowClipboard("host")
                        .catch((error: unknown) =>
                          shell.toast(messageOf(error), { kind: "error" }),
                        );
                    }}
                  >
                    Allow for this host
                  </button>
                ) : null}
                <button
                  type="button"
                  aria-label="Dismiss clipboard notice"
                  className="hover:text-foreground"
                  onClick={() => focusedController.dismissClipboardNotice()}
                >
                  ×
                </button>
              </span>
            ) : undefined}
          </>
        }
        sidebarLayout={sidebar}
        onSidebarLayoutChange={(next) => shell.windowLayout.setSidebar(next)}
        inspectorWidth={inspectorWidth}
        onInspectorWidthChange={(width) => shell.windowLayout.setInspectorWidth(width)}
        inspectorRequest={inspectorRequest?.seq}
        navSheet={navSheet}
        onNavSheetChange={(open) => shell.windowLayout.setNavSheet(open)}
        onModeChange={(mode) => shell.windowLayout.setFrameMode(mode, "desktop")}
        menu={menu}
        onSearch={() => shell.commands.run("palette.open")}
        onDismiss={() => shell.focusActivePane()}
        inspectorOverlay={
          capturesOpen ? (
            <CapturesPanel
              store={shell.captures}
              onCopy={(text) => shell.terminalTools.copyText(text)}
              onClose={() => shell.terminalTools.closeCaptures()}
            />
          ) : undefined
        }
        onCloseInspectorOverlay={() => shell.terminalTools.closeCaptures()}
        inspector={
          inspector ? (
            <Inspector
              store={inspector}
              project={project}
              shell={shell}
              visible={!startOpen}
              onOpenFile={showFile}
              {...(editor ? { editor } : {})}
            />
          ) : undefined
        }
        shortcuts={{
          sidebar: chord("hosts.toggle"),
          palette: chord("palette.open"),
        }}
        windowControls={
          <WindowControls
            platform={shell.platform === "mac" ? "mac" : "other"}
            minimizeBehavior={minimizeBehavior}
            closeBehavior={closeBehavior}
            maximized={windowMaximized}
            onMinimize={() => shell.windowLifecycle.minimizeWindow()}
            onToggleMaximize={() => shell.windowLifecycle.toggleWindowMaximize()}
            onClose={() => shell.windowLifecycle.requestCloseWindow()}
          />
        }
        banner={<>{shell.migration && <MigrationBanner store={shell.migration} />}</>}
        cover={startOpen ? <Start shell={shell} /> : undefined}
        sidebar={
          <HostSidebar
            shell={shell}
            inspector={inspector}
            editor={editor}
            onShowWorkspace={showWorkspace}
          />
        }
        rail={<Rail shell={shell} />}
      >
        {/* The work area never scrolls sideways; only the tab strip does. */}
        <div
          data-prod={prod}
          className="relative flex h-full min-h-0 min-w-0 flex-col overflow-hidden"
        >
          {prod && (
            // Over the strip's top edge, so showing it moves nothing.
            <div
              aria-hidden
              data-testid="prod-line"
              className="pointer-events-none absolute inset-x-0 top-0 z-10 h-0.5 bg-prod"
            />
          )}
          {!phone && (
            <TabStrip
              shell={shell}
              files={editor && project ? fileTabsView(project.id, editor) : undefined}
            />
          )}
          <FirstLaunchHint shell={shell} phone={phone} />
          <AutoInputReport store={shell.terminalInput.automaticInput} />
          {project && <MissingSpaceBanner shell={shell} project={project} />}
          {/* One 8 px gutter with the tab strip: the first tab starts where the pane card does.
              The card reaches the status bar, as the Inspector's tree does; on a phone it
              keeps the gutter above the input row. */}
          <div
            data-work-area
            className={`relative min-h-0 min-w-0 flex-1 overflow-hidden px-2${phone ? " pb-2" : ""}`}
          >
            {/* Under an open file the sessions keep running, out of reach of focus. */}
            <div className="contents" inert={editing && !suspended}>
              {tabs
                .filter((tab) => tab.kind === "preview")
                .map((tab) => (
                  <WebPreview
                    key={tab.id}
                    shell={shell}
                    tab={tab}
                    visible={activeTabId === tab.id && !startOpen && !(editing && !suspended)}
                  />
                ))}
              {active?.kind === "preview" ? null : active?.diff && inspector?.git ? (
                diffProject?.path === active.diff.root && diffProject.host === active.host ? (
                  <GitDiffTab
                    key={JSON.stringify([active.id, active.diff.revision])}
                    git={inspector.git}
                    project={active.project}
                    path={active.diff.path}
                    diffNotes={shell.diffNotes.client}
                    sendSelection={(text) =>
                      shell.agentContext.showAgentContext(
                        active.project,
                        "Send selection to agent",
                        text,
                      )
                    }
                    agentTargets={() => shell.diffNotes.targets(active.project, agentSnapshot)}
                    sendNotes={(paneId, payload, sentNotes) =>
                      shell.diffNotes.send(active.project, paneId, payload, sentNotes)
                    }
                    location={
                      (diffProject.host === null
                        ? "This computer"
                        : (hostSnapshot.view.hosts.find((h) => h.id === diffProject.host)?.label ??
                          "Saved host")) +
                      " / " +
                      diffProject.name
                    }
                    {...(editor && active.diff.editorPath
                      ? {
                          openFile: () => {
                            const path = active.diff!.editorPath!;
                            void inspector.client
                              .context(diffProject.id)
                              .then((context) => {
                                if (
                                  workspace.activeTab?.id !== active.id ||
                                  workspace.activeTab?.diff?.revision !== active.diff?.revision ||
                                  !shell.projects
                                    .getSnapshot()
                                    .projects.some(
                                      (p) =>
                                        p.id === diffProject.id &&
                                        p.host === diffProject.host &&
                                        p.path === diffProject.path,
                                    )
                                )
                                  return;
                                showFile();
                                editor.open({
                                  projectId: diffProject.id,
                                  projectName: diffProject.name,
                                  host:
                                    diffProject.host === null
                                      ? "This computer"
                                      : (hostSnapshot.view.hosts.find(
                                          (h) => h.id === diffProject.host,
                                        )?.label ?? "Saved host"),
                                  hostId: diffProject.host,
                                  scope: {
                                    host: diffProject.host,
                                    root: diffProject.path,
                                    context,
                                  },
                                  files: inspector.client,
                                  path,
                                });
                              })
                              .catch((e: unknown) =>
                                shell.toast(
                                  e instanceof Error ? e.message : "Could not open file.",
                                  { kind: "error" },
                                ),
                              );
                          },
                        }
                      : {})}
                    scope={active.diff.scope}
                  />
                ) : (
                  <p>The project folder changed. Reopen the diff from Changes.</p>
                )
              ) : active ? (
                <div className="flex h-full min-h-0 flex-col">
                  <SplitBanner shell={shell} tabId={active.id} />
                  <WindowBar shell={shell} tabId={active.id} />
                  <div className="min-h-0 flex-1">
                    <PaneTree
                      key={active.id}
                      covered={editing && !suspended}
                      workspace={workspace}
                      broadcast={shell.terminalInput.broadcast}
                      tab={active}
                      shell={shell}
                      maximized={phone || maximized === active.id}
                      onRestore={phone ? undefined : () => shell.tabs.toggleMaximize(active.id)}
                      {...(phone
                        ? {}
                        : {
                            // The corner buttons act on their own pane, focused first.
                            onMaximize: (paneId: string) => {
                              if (maximized !== active.id)
                                workspace.focusPane(paneId, { focusTerminal: false });
                              shell.tabs.toggleMaximize(active.id);
                            },
                            onClosePane: (paneId: string) => {
                              workspace.focusPane(paneId, { focusTerminal: false });
                              shell.tabs.requestClosePane();
                            },
                          })}
                      onSpace={shell.tabs.setWorkArea}
                      projectOf={projectOf}
                      onUnlockVault={(retry) => shell.hostActions.unlockVaultThen(retry)}
                      onFixRuntime={(host) =>
                        shell.settings.open({ group: "terminal", ...(host && { host }) })
                      }
                      {...(shell.sync
                        ? {
                            onReview: (retry: () => void, host: string | undefined) =>
                              shell.hostActions.reviewSyncThen(retry, host),
                          }
                        : {})}
                    />
                  </div>
                </div>
              ) : picked ? (
                <ProjectEmpty
                  message={`No open tabs in ${picked.name}`}
                  place={`${picked.path} on ${
                    picked.host === null
                      ? "This computer"
                      : (hostSnapshot.view.hosts.find((h) => h.id === picked.host)?.label ??
                        "a deleted host")
                  }`}
                  onOpen={() => void shell.tabs.newTerminalIn(picked)}
                  // The launcher, as the reference's "New tab…" opens it.
                  onNewTab={(opener) => shell.tabs.openTabLauncher(opener, picked)}
                />
              ) : pickedHost ? (
                <ProjectEmpty
                  message={`No open tabs on ${
                    hostSnapshot.view.hosts.find((h) => h.id === pickedHost.id)?.label ??
                    pickedHost.label ??
                    "Saved host"
                  }`}
                  onOpen={() => void shell.tabs.newTabHere()}
                />
              ) : (
                <EmptyState shell={shell} chord={chord} />
              )}
            </div>
            {editor && !(phone && suspended) && (
              <EditorPane
                suspended={suspended}
                store={editor}
                projectId={project?.id}
                shell={shell}
              />
            )}
          </div>
        </div>
      </ResponsiveFrame>
      {shell.settings.client ? (
        <SettingsMount
          backToMore={phone && phoneTab === "More" && !navSheet && !startOpen}
          controller={shell.settings.controller}
          client={shell.settings.client}
          hosts={settingsHosts}
          identities={vault.identities}
          historyShell={shell}
          preflight={shell.preflight}
          agents={shell.agents}
          installs={shell.installs}
          dependencies={shell.dependencies}
          onOpenHostTools={(id) => shell.hostActions.openHostTools(id, true)}
          notify={(text) => shell.toast(text)}
          trayAvailable={lifecycleStatus.trayAvailable}
          updates={shell.updates}
          restartImpact={shutdownImpact}
          onWatchRestartImpact={watchRestartImpact}
          onChange={(views, host) => shell.settings.take(views, host)}
          shortcuts={{
            platform: shell.platform,
            labelOf: (id) => shell.commands.get(id)?.label ?? id,
          }}
        />
      ) : null}
      {quitDialogOpen && (
        <QuitDialog
          impact={shutdownImpact}
          onKeepRunning={() => shell.windowLifecycle.closeQuitDialog()}
          onConfirmQuit={() => shell.windowLifecycle.confirmQuit()}
        />
      )}
      {hostTools && (
        <HostToolsDialog
          backToMore={phone && phoneTab === "More" && !navSheet && !startOpen}
          shell={shell}
          key={hostTools.section ?? "Hosts"}
          initialHost={hostTools.host}
          initialSection={hostTools.section}
          initialQueueOpen={hostTools.queueExpanded}
          initialEdit={hostTools.edit}
          initialGroup={hostTools.group}
          initialTerminalTab={hostTools.terminalTab}
          initialVaultTab={hostTools.vaultTab}
          initialSnippet={hostTools.snippet}
          tunnelProject={hostTools.tunnelProject}
          onClose={() => shell.hostActions.closeHostTools()}
          onShowWorkspace={showWorkspace}
        />
      )}
      {/* The rail and palette can launch Add host while the tree is detached. */}
      {addingHost && (
        <AddHostDialog
          phone={phone}
          shell={shell}
          identities={vault.identities}
          mode={addHostMode}
          onOpened={showWorkspace}
          onClose={() => {
            shell.hostActions.addHostDone();
            requestAnimationFrame(() => {
              if (focusFellBack()) shell.focusActivePane();
            });
          }}
        />
      )}
      <DeleteHostQuestion shell={shell} />
      {guardHelper && (
        <HostGuardHelperDialog
          key={guardHelper}
          client={shell.guard}
          hostId={guardHelper}
          label={hostSnapshot.view.hosts.find((h) => h.id === guardHelper)?.label ?? ""}
          watch={loginWatch(
            hostSnapshot.view.hosts.find((h) => h.id === guardHelper),
            hostLinks.get(guardHelper),
            vault.identities,
          )}
          onClose={() => shell.hostActions.closeGuardHelper()}
        />
      )}
      {workspaceAction && (
        <NamedWorkspaceDialog key={workspaceAction} action={workspaceAction} shell={shell} />
      )}
      <TabDialogs shell={shell} />
      {agentContext?.upload && agentContext.targets[0] ? (
        <AgentUploadDialog
          shell={shell}
          project={agentContext.project}
          destination={agentContext.upload}
          target={agentContext.targets[0]}
        />
      ) : (
        agentContext && (
          <SendNotesDialog
            title={agentContext.title}
            targets={agentContext.targets}
            formatted={agentContext.payload}
            onClose={() => shell.agentContext.closeAgentContext()}
            onSent={() => shell.agentContext.closeAgentContext()}
            onSend={(paneId, confirmation) => {
              const target = agentContext.targets.find((candidate) => candidate.paneId === paneId);
              return target
                ? shell.agentContext.sendAgentContext(
                    agentContext.project,
                    target,
                    agentContext.payload,
                    confirmation,
                  )
                : Promise.resolve({ ok: false, reason: "The selected agent session changed." });
            }}
          />
        )
      )}
      <UnmountedPanePrompts
        shell={shell}
        mountedTab={active?.diff ? undefined : active}
        projects={projects.projects}
      />
      {restorePath && (
        <ProjectDialog
          shell={shell}
          mode={{
            kind: "path",
            project: restorePath.project,
            onPathConfirmed: () => shell.savedWorkspaces.finishRestorePath(true),
          }}
          onClose={() => shell.savedWorkspaces.finishRestorePath()}
        />
      )}
      {launcherWorktree && (
        <TaskWorktreesDialog
          shell={shell}
          project={launcherWorktree}
          onClose={() => shell.tabs.closeLauncherWorktree()}
          revealInTree
        />
      )}
      <Palette shell={shell} />
      {deviceViewOpen && shell.deviceView && (
        <Suspense fallback={null}>
          <DeviceViewDialog
            client={shell.deviceView}
            onClose={() => shell.setState({ ...shell.getState(), deviceViewOpen: false })}
          />
        </Suspense>
      )}
      {outputViewer && shell.terminalTools.outputsClient && (
        <Suspense fallback={null}>
          <OutputViewer
            key={outputViewer.output.id}
            client={shell.terminalTools.outputsClient}
            output={outputViewer.output}
            title={outputViewer.title}
            config={shell.settings.terminalFeed(null).current()}
            copy={(text) => shell.terminalTools.writeClipboardText(text)}
            onUnlock={() => shell.terminalTools.unlockForOutput()}
            onClose={() => shell.terminalTools.closeOutput()}
          />
        </Suspense>
      )}
      {serialOpen && shell.serial && (
        <Suspense fallback={null}>
          <SerialPortDialog
            client={shell.serial}
            onOpen={(port) => shell.tabs.openSerial(port)}
            onClose={() => shell.serialPicker.setOpen(false)}
          />
        </Suspense>
      )}
      <TooltipLayer />
      <ShellToasts shell={shell} />
    </ToastProvider>
  );
}

const noSubscribe = (): (() => void) => () => {};

/** The saved hosts, in the frame's sidebar slot. */
function HostSidebar({
  shell,
  inspector,
  editor,
  onShowWorkspace,
}: {
  shell: Workbench;
  inspector: InspectorStore | undefined;
  editor: EditorStore | undefined;
  onShowWorkspace: () => void;
}) {
  const t = useUiText();
  const { dismiss, phone } = useFrame();
  const vault = useSyncExternalStore(shell.vault.subscribe, shell.vault.getSnapshot);
  const showAgentsRegion = useSyncExternalStore(
    shell.settings.subscribeApp,
    () => shell.settings.agentsRegion,
  );
  const reason = shell.commands.unavailableReason("app.settings");
  const keymap = useKeymap(shell);
  const settingsChord = keymap.chords("app.settings")[0];
  // The divider share and the collapsed flag live in the store, so the rail round-trip keeps them.
  const chrome = useSyncExternalStore(shell.agentSessions?.subscribeChrome ?? noSubscribe, () =>
    shell.agentSessions?.getChrome(),
  );
  const share = chrome?.share ?? AGENTS_DEFAULT;
  const collapsed = chrome?.collapsed ?? false;
  // A closed Hosts region leaves the height to Agents, with no divider to drag.
  const [hostsOpen, setHostsOpen] = useState(true);
  const setShare = (next: number) => shell.agentSessions?.setShare(next);
  const container = useRef<HTMLDivElement>(null);
  const agents = shell.agentSessions;
  // The divider and the Agents region sit above the bottom bar: the hosts part
  // and the Agents part share the height above the bar by `share`, and the
  // divider's drag math uses that area, not the whole sidebar.
  const below = agents && (
    <>
      {/* A focusable window splitter: a separator that takes pointer and key handlers. */}
      {!collapsed && hostsOpen && (
        <>
          {/* oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- a focusable separator is the WAI-ARIA window splitter */}
          <hr
            aria-orientation="horizontal"
            aria-valuemin={AGENTS_MIN}
            aria-valuemax={AGENTS_MAX}
            aria-valuenow={share}
            aria-label="Resize Agents"
            // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a window splitter takes focus
            tabIndex={0}
            // One hairline, as in the reference, on a 7 px band that takes the drag.
            className="mx-1.5 my-0 box-border h-[7px] shrink-0 cursor-row-resize border-0 bg-line bg-clip-content py-[3px] hover:bg-line-strong"
            onKeyDown={(event) => {
              const next = keyShare(share, event.key);
              if (next === undefined) return;
              event.preventDefault();
              setShare(next);
            }}
            onPointerDown={(event) => {
              event.currentTarget.setPointerCapture(event.pointerId);
            }}
            onPointerMove={(event) => {
              if (!event.currentTarget.hasPointerCapture(event.pointerId)) return;
              const box = container.current?.getBoundingClientRect();
              if (!box) return;
              setShare(dragShare(event.clientY - box.top, box.height));
            }}
            onPointerUp={(event) => {
              event.currentTarget.releasePointerCapture(event.pointerId);
            }}
          />
        </>
      )}
      <div
        style={{ flex: collapsed ? "0 0 auto" : hostsOpen ? `${share} 1 0%` : "1 1 0%" }}
        className="flex min-h-0 flex-col"
      >
        <AgentsRegion store={agents} shell={shell} />
      </div>
    </>
  );
  const panel = (
    <HostsPanel
      shell={shell}
      phone={phone === true}
      {...(inspector && { inspector })}
      {...(editor && { editor })}
      onConnect={(host: HostView) => {
        shell.tabs.connectHost(host);
        // A sheet covers the terminal, so connecting puts it away.
        dismiss();
      }}
      onDone={dismiss}
      onHostOpened={onShowWorkspace}
      {...(shell.files ? { onFiles: (host: HostView) => shell.hostActions.openFiles(host) } : {})}
      identities={vault.identities}
      footer={
        <>
          <Button
            size="sm"
            variant="ghost"
            className={SIDEBAR_ROW}
            icon={<Wrench />}
            onClick={() =>
              shell.hostActions.openHostTools(shell.hostActions.focusedHost()?.id ?? null)
            }
          >
            Host tools
          </Button>
          <Button
            size="sm"
            variant="ghost"
            className={SIDEBAR_ROW}
            icon={<Preferences />}
            {...(reason ? { disabled: true, reason } : {})}
            {...(settingsChord && {
              kbd: displayChord(settingsChord, shell.platform),
              // The row hides its key; the tooltip shows it, as the rail's does.
              "data-tip": "Settings",
            })}
            onClick={() => {
              shell.commands.run("app.settings");
              // A sheet covers the dialog's opener, so opening Settings puts it away.
              dismiss();
            }}
          >
            {t("Settings")}
          </Button>
        </>
      }
      onRegionOpenChange={setHostsOpen}
      {...(agents && !phone && showAgentsRegion
        ? {
            below,
            hostsFlex: collapsed ? "1 1 0%" : `${100 - share} 1 0%`,
            containerRef: container,
          }
        : {})}
    />
  );
  return panel;
}

/** An app menu entry for a registered command: it runs it, or shows why it cannot. */
function appEntry(
  shell: Workbench,
  id: string,
  icon: React.ReactNode,
  t: (label: string) => string,
): MenuEntry {
  const command = shell.commands.get(id);
  if (!command) throw new Error(`command ${id} is not registered`);
  // Read when the menu opens: the menu is built per render, availability is not cached.
  const reason = shell.commands.unavailableReason(id);
  return {
    label: t(command.label),
    icon,
    ...(reason === undefined ? { run: () => shell.commands.run(id) } : { reason }),
  };
}

/**
 * A project picked in the host tree, or a host's tabs with no project, with
 * no open tab: its name, its folder and host, and the ways to open one. New
 * tab does what the strip's New tab does; a host with no project has only
 * Open terminal.
 */
function ProjectEmpty({
  message,
  place,
  onOpen,
  onNewTab,
}: {
  message: string;
  place?: string;
  onOpen: () => void;
  onNewTab?: (opener: HTMLElement) => void;
}) {
  return (
    <section
      aria-label={message}
      data-project-empty=""
      className="flex h-full flex-col items-center justify-center gap-1.5 p-6 text-center text-muted"
    >
      <p className="text-[length:var(--tm-fs-md)] font-medium text-foreground">{message}</p>
      {place && <p className="text-[length:var(--tm-fs-sm)]">{place}</p>}
      {/* One row, both buttons the same size, as the reference has. */}
      <span className="mt-3 grid auto-cols-fr grid-flow-col items-stretch gap-2">
        <Button variant="primary" icon={<TerminalMark />} onClick={onOpen}>
          Open terminal
        </Button>
        {onNewTab && <Button onClick={(event) => onNewTab(event.currentTarget)}>New tab…</Button>}
      </span>
    </section>
  );
}

/** What the window shows with every tab closed: the ways to start. */
function EmptyState({
  shell,
  chord,
}: {
  shell: Workbench;
  chord: (action: "tab.new" | "hosts.add" | "palette.open") => string;
}) {
  const rows = [
    {
      label: "New local terminal",
      Icon: TerminalTab,
      hint: chord("tab.new"),
      run: "tab.new",
    },
    {
      label: "Add host",
      Icon: Server,
      hint: chord("hosts.add"),
      run: "hosts.add",
    },
    {
      label: "All commands",
      Icon: CommandKey,
      hint: chord("palette.open"),
      run: "palette.open",
    },
  ] as const;
  return (
    <div className="flex h-full flex-col items-center justify-center p-6">
      <div className="w-full max-w-sm">
        <div className="mb-5 flex items-center gap-3">
          <span className="flex size-10 items-center justify-center rounded-xl border border-line-strong bg-surface-2 font-mono text-lg font-semibold text-accent">
            Ï„
          </span>
          <div>
            <p className="font-semibold">No open terminals.</p>
            <p className="text-[13px] text-muted">Open a shell here or on a saved host.</p>
          </div>
        </div>
        <div className="flex flex-col gap-1">
          {rows.map((row) => (
            <button
              key={row.label}
              type="button"
              onClick={() => shell.commands.run(row.run)}
              className="group flex h-11 items-center gap-3 rounded-lg border border-line bg-surface-1 px-3 text-left text-[13px] font-medium transition-colors hover:border-line-strong hover:bg-surface-2"
            >
              <row.Icon className="size-4 text-muted group-hover:text-accent" />
              <span className="flex-1">{row.label}</span>
              {row.hint && <kbd className="tm-keycap">{row.hint}</kbd>}
            </button>
          ))}
        </div>
      </div>
    </div>
  );
}

/** Shows the shell's workspace messages in the app-wide toast. */
function ShellToasts({ shell }: { shell: Workbench }) {
  const toast = useToast();
  useEffect(() => shell.onToast(toast), [shell, toast]);
  return null;
}

/**
 * Renders paste confirmations for background panes whose
 * `<PaneTree>` is currently unmounted (for example while viewing a diff tab).
 */
function UnmountedPanePrompts({
  shell,
  mountedTab,
  projects,
}: {
  shell: Workbench;
  mountedTab: Tab | undefined;
  projects: readonly ProjectView[];
}) {
  const { workspace } = shell;
  const subscribe = useCallback(
    (notify: () => void) => {
      let controllerStops: (() => void)[] = [];
      const syncControllers = () => {
        for (const stop of controllerStops) stop();
        controllerStops = [];
        for (const tab of workspace.getSnapshot().tabs) {
          for (const id of paneIds(tab.root)) {
            const controller = workspace.terminal(id);
            if (controller) controllerStops.push(controller.subscribe(notify));
          }
        }
      };
      syncControllers();
      const stopWorkspace = workspace.subscribe(() => {
        syncControllers();
        notify();
      });
      return () => {
        stopWorkspace();
        for (const stop of controllerStops) stop();
      };
    },
    [workspace],
  );
  const names = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getSnapshot);
  const mountedPanes = useMemo(
    () => new Set(mountedTab ? paneIds(mountedTab.root) : []),
    [mountedTab],
  );
  const pending = useSyncExternalStore(subscribe, () => {
    for (const tab of workspace.getSnapshot().tabs) {
      for (const id of paneIds(tab.root)) {
        if (mountedPanes.has(id)) continue;
        const controller = workspace.terminal(id);
        if (!controller) continue;
        if (controller.getPasteRequest()) {
          return `${tab.id}:${id}`;
        }
      }
    }
    return undefined;
  });
  if (!pending) return null;
  const sep = pending.indexOf(":");
  const tabId = pending.slice(0, sep);
  const paneId = pending.slice(sep + 1);
  const tab = workspace.getSnapshot().tabs.find((entry) => entry.id === tabId);
  const controller = workspace.terminal(paneId);
  if (!tab || !controller) return null;
  const pasteRequest = controller.getPasteRequest();
  const projectPath = paneProjectPath(controller.spec, tab, projects);
  const tabTitle = names.get(tab.id) ?? tab.name;
  if (pasteRequest) {
    return (
      <PasteConfirmDialog
        request={pasteRequest}
        host={controller.spec.kind === "local" ? "This computer" : controller.defaultTitle}
        project={projectPath}
        tab={tabTitle}
        onAnswer={(paste) => controller.answerPaste(paste)}
      />
    );
  }
  return null;
}

/** Restore choices stay in the affected project's work area. */
function MissingSpaceBanner({ shell, project }: { shell: Workbench; project: ProjectView }) {
  const subscribe = useCallback(
    (notify: () => void) => {
      const stops = [
        shell.subscribe(notify),
        shell.workspace.subscribe(notify),
        shell.inventory?.subscribe(notify),
      ];
      return () => {
        for (const stop of stops) stop?.();
      };
    },
    [shell],
  );
  const eligible = useSyncExternalStore(subscribe, () =>
    shell.savedWorkspaces.canCheckRestoredSpace(project),
  );
  const link = useSyncExternalStore(subscribe, () =>
    project.host ? shell.getState().hostLinks.get(project.host) : undefined,
  );
  const inventory = useSyncExternalStore(subscribe, () =>
    project.host ? shell.inventory?.state(project.host) : undefined,
  );
  useEffect(() => {
    if (eligible && !inventory?.scanning) shell.savedWorkspaces.checkRestoredSpace(project);
    // oxlint-disable-next-line react/exhaustive-effect-dependencies -- a new connection or inventory invalidates the previous desktop observation.
  }, [shell, project, eligible, link, inventory?.view, inventory?.scanning]);
  const count = useSyncExternalStore(
    subscribe,
    () => shell.savedWorkspaces.missingSpaceSessions(project)?.length,
  );
  if (count === undefined || project.origin.kind !== "herdr") return null;
  return (
    <section
      aria-label={`Restore ${project.name}`}
      className="flex shrink-0 flex-wrap items-center gap-2 border-b border-line px-3 py-2 text-sm"
    >
      <p className="mr-auto">
        <strong>
          Herdr space {project.origin.space} for {project.name} no longer exists.
        </strong>
      </p>
      <Button size="sm" onClick={() => shell.savedWorkspaces.freshTerminalForMissingSpace(project)}>
        Open with fresh terminals
      </Button>
      {count > 0 && (
        <Button size="sm" onClick={() => shell.savedWorkspaces.reopenMissingSpaceTmux(project)}>
          Reopen tmux tabs ({count})
        </Button>
      )}
      <Button
        size="sm"
        disabled={!shell.savedWorkspaces.canForgetRecent}
        {...(!shell.savedWorkspaces.canForgetRecent
          ? { reason: "Recent projects are unavailable in this window" }
          : {})}
        onClick={() => void shell.savedWorkspaces.forgetMissingSpace(project)}
      >
        Remove from recent
      </Button>
      <Button
        size="sm"
        variant="ghost"
        onClick={() => shell.savedWorkspaces.dismissMissingSpace(project)}
      >
        Dismiss
      </Button>
    </section>
  );
}
