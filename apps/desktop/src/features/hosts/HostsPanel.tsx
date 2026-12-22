// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Hosts region of the sidebar: its header with Collapse all and its
// menu, the search box, the host tree, the first-run card, and the editors
// for hosts and groups. The hosts come from the hosts store, the projects
// from the projects store, the tabs from the workspace, and the open
// branches from the tree state, so a collapse here closes no tab.

import {
  type ComponentProps,
  type ReactNode,
  type Ref,
  useCallback,
  useDeferredValue,
  useEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
  useEffectEvent,
} from "react";
import { flushSync } from "react-dom";

import { Button, IconButton } from "@/design/Button.tsx";
import {
  Close,
  CollapseAll,
  Connected,
  Copy,
  ExpandAll,
  FolderOpen,
  FolderPlus,
  Info,
  Layers,
  More,
  Pencil,
  Plus,
  Power,
  Preferences,
  Reveal,
  Search,
  Server,
  TerminalMark,
  TerminalTab,
  Trash,
  Wrench,
} from "@/design/icons.tsx";
import { type MenuEntry, Menu, useMenu } from "@/design/Menu.tsx";
import { tabActions } from "@/features/workspace/TabActions.tsx";
import { TabAgentIcon } from "@/features/workspace/AgentTabStatus.tsx";
import { useKeymap } from "@/app/use-keymap.ts";
import { HOME_PROJECT } from "@/features/workspace/workspace.ts";
import type { HostView, LinkView, IdentityView, ProjectView } from "@/ipc/index.ts";
import type { Workbench } from "@/app/workbench.ts";

import { PhoneHostCards } from "@/features/mobile/PhoneHostCards.tsx";
import type { InspectorStore } from "@/features/inspector/inspector-store.ts";
import type { EditorStore } from "@/features/editor/editor-store.ts";
import { AddHostDialog } from "./AddHostDialog.tsx";
import { CloudMachinesDialog } from "./CloudMachinesDialog.tsx";
import type { AddHostMode } from "./add-host.ts";
import { THIS_COMPUTER, hostNodes, useTabRefs } from "./host-nodes.ts";
import type { HostNode } from "./host-tree.ts";
import { HostTree } from "./HostTree.tsx";
import { HostFixDialog, HostLinkStatus, useHostLink, useHostReconnect } from "./HostLinkStatus.tsx";
import { type HostStatusView, connectionOf } from "./host-status.ts";
import { messageOf } from "./hosts-store.ts";
import { useTaskWorktrees } from "./use-task-worktrees.ts";
import { TaskWorktreeDetails, TaskWorktreesDialog } from "./TaskWorktreesDialog.tsx";
import type { TaskWorktreeView } from "@/ipc/projects.ts";
import { ProjectDialog, type ProjectDialogMode } from "./ProjectDialog.tsx";
import { NEEDS_HOST_LINK, ProjectRowMenu, RemoveProjectDialog } from "./ProjectRowMenu.tsx";
import { orderHosts } from "./reorder.ts";
import { hostTag } from "./host-tag.ts";
import { searchHosts } from "./search.ts";
import { RegionHead } from "@/features/sidebar/RegionHead.tsx";
import { formatEndpoint } from "@/features/ssh/destination.ts";
import { SIDEBAR_ROW_FILL } from "@/features/sidebar/sidebar-style.ts";

/** Why Reveal active tab is unavailable. */
export const NO_OPEN_TAB = "No tab is open";
/** What Reveal active tab says when the tab has no row. */
const NO_TAB_ROW = "The active tab has no row in the host tree";

const NO_IDENTITIES: readonly IdentityView[] = [];

/** Gives the keyboard to the tree's current row, in the sidebar that holds `from`. */
function focusTreeRow(from: Element): void {
  from.closest("aside")?.querySelector<HTMLElement>('[role="treeitem"][tabindex="0"]')?.focus();
}
const noop = () => {};
interface HostsPanelProps {
  phone?: boolean;
  inspector?: InspectorStore;
  editor?: EditorStore;
  shell: Workbench;
  /** Connects to a saved host. */
  onConnect: (host: HostView) => void;
  /** Runs after the tree opened or showed a tab, so a sheet can put itself away. */
  onDone?: () => void;
  /** Shows the terminal opened by the Add host wizard. */
  onHostOpened?: () => void;
  /** Opens a host's files; without it the host menu has no Files. */
  onFiles?: (host: HostView) => void;
  identities?: readonly IdentityView[];
  /** Controls at the start of the bottom bar, such as Settings. */
  footer?: ReactNode;
  /** Rendered just above the bottom bar: the divider and the Agents region. */
  below?: ReactNode;
  /** The hosts part's flex, so it and the Agents part share the height above the bar. */
  hostsFlex?: string;
  /** The area above the bar, so the divider's drag math uses it, not the whole sidebar. */
  containerRef?: Ref<HTMLDivElement>;
  /** Hears the Hosts region open or close, so the divider below can step aside. */
  onRegionOpenChange?: (open: boolean) => void;
}

export function HostsPanel({
  phone = false,
  inspector,
  editor,
  shell,
  onConnect,
  onDone = noop,
  onHostOpened = onDone,
  onFiles,
  identities = NO_IDENTITIES,
  footer,
  below,
  hostsFlex,
  containerRef,
  onRegionOpenChange,
}: HostsPanelProps) {
  const store = shell.hosts;
  const state = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const keymap = useKeymap(shell);
  const projects = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const { tabs, activeTabId } = useSyncExternalStore(
    shell.workspace.subscribe,
    shell.workspace.getSnapshot,
  );
  // Picking a project with no tab changes the shell's state, not the workspace's.
  const { maximized, pickedProject, treeFocus } = useSyncExternalStore(
    shell.subscribe,
    shell.getState,
  );
  const ownTag = useSyncExternalStore(shell.settings.subscribeTags, shell.settings.getTagLookup);
  const tagOf = useCallback(
    (host: HostNode) => hostTag(host.id === null ? undefined : ownTag(host.id)),
    [ownTag],
  );
  const [query, setQuery] = useState("");
  // The search field shows only when asked for: the palette finds hosts too.
  const [searching, setSearching] = useState(false);
  const searchShown = searching || query !== "";
  // The Hosts region opens and closes from its head; closing it closes nothing.
  const [regionOpen, setRegionOpen] = useState(true);
  const setRegion = (next: boolean) => {
    setRegionOpen(next);
    onRegionOpenChange?.(next);
  };
  const toggleRegion = () => setRegion(!regionOpen);
  const [taskProject, setTaskProject] = useState<ProjectView>();
  const [selectedTask, setSelectedTask] = useState<{
    project: ProjectView;
    task: TaskWorktreeView;
  }>();
  const taskTrees = useTaskWorktrees(shell, projects.projects);
  if (
    selectedTask &&
    !taskTrees
      .get(selectedTask.project.id)
      ?.some(
        (task) =>
          task.path === selectedTask.task.path &&
          task.branch === selectedTask.task.branch &&
          task.identity === selectedTask.task.identity,
      )
  )
    setSelectedTask(undefined);
  const openTask = (project: ProjectView, task: TaskWorktreeView) =>
    setSelectedTask({ project, task });
  const [showMachines, setShowMachines] = useState(false);
  const [removing, setRemoving] = useState<{ project: ProjectView; host: string }>();
  const [projectDialog, setProjectDialog] = useState<ProjectDialogMode>();
  const [fixing, setFixing] = useState<{ host: HostView; status: HostStatusView }>();
  // The dialog follows the host's status while it is open.
  const fixingLink = useHostLink(shell.hostLinks, fixing?.host.id);
  const fixingStatus = fixingLink?.kind === "status" ? fixingLink : fixing?.status;
  const hostReconnect = useHostReconnect(shell.hostLinks);
  const reconnectHost = (host: HostView) =>
    hostReconnect
      .reconnect(host.id)
      .catch((error: unknown) =>
        store.notify(`Could not reconnect ${host.label}: ${messageOf(error)}`),
      );
  // Until the list is in, a new project could not be told from one it holds.
  const projectsReady = projects.status === "ready";
  const NOT_READY =
    projects.status === "failed" ? "Projects are unavailable" : "The projects are loading";
  const deferred = useDeferredValue(query);
  // Clearing the search shows every host at once, so a reveal finds its row.
  const deferredQuery = query.trim() ? deferred : "";
  const { hosts: saved, order: hostOrder } = state.view;
  const canReorder = query.trim() === "";

  // Search narrows the hosts, best match first; without one they follow saved order.
  // O(H) without search, O(H log H) with search.
  const matches = useMemo(
    () =>
      deferredQuery.trim()
        ? searchHosts(saved, deferredQuery, store.groupName).map((m) => m.host)
        : orderHosts(saved, hostOrder),
    [saved, hostOrder, deferredQuery, store],
  );
  // Each tab goes where the shell places it (rule H1), the place a
  // project's selection follows too. O(panes).
  const { tabRefs, hostLabels } = useTabRefs(shell);

  const hosts = useMemo<HostNode[]>(() => {
    const needle = deferredQuery.trim().toLowerCase();
    return hostNodes({
      local: !needle || THIS_COMPUTER.toLowerCase().includes(needle),
      listed: matches,
      saved,
      tabs: tabRefs,
      hostLabels,
      state: { status: state.status, error: state.error },
      // A host that holds tabs but is not saved, or not read yet, keeps its
      // tabs in reach under a row that says why.
      unlisted: !needle,
    });
  }, [matches, deferredQuery, saved, tabRefs, hostLabels, state.status, state.error]);

  const aside = useRef<HTMLElement>(null);
  // The mode Add host shows, while it is open.
  const [adding, setAdding] = useState<AddHostMode>();
  // A saved host Add host checks: its fields filled, its ProxyCommand read-only.
  const [checking, setChecking] = useState<HostView>();
  // A host whose changed key is verified: its Check dialog connects at once.
  const [verifying, setVerifying] = useState<HostView>();
  // The tree was asked to take the keyboard as it showed: its search does.
  const search = useRef<HTMLInputElement>(null);
  const focusSeen = useRef(treeFocus);
  const takeFocus = useEffectEvent(() => {
    if (search.current?.isConnected) {
      search.current.focus();
      return;
    }
    // A closed region opens first, so the tree has a row to take the keyboard.
    flushSync(() => setRegion(true));
    const into = aside.current;
    (
      into?.querySelector<HTMLElement>('[role="treeitem"][tabindex="0"]') ??
      into?.querySelector<HTMLElement>("h2 button[aria-expanded]")
    )?.focus();
  });
  useEffect(() => {
    if (treeFocus === focusSeen.current) return;
    focusSeen.current = treeFocus;
    takeFocus();
  }, [treeFocus]);
  const home = projects.projects.find((p) => p.host === null && p.id === HOME_PROJECT);
  const newTerminal = (project: ProjectView) => {
    if (shell.tabs.newTerminalIn(project).ok) onDone();
  };

  const hostMenuEntries = (host: HostNode, link?: LinkView): MenuEntry[] => {
    const view = host.saved;
    const openSettings = () => shell.hostActions.openHostSettings(view?.id ?? null);
    const settings = {
      label: view ? "Host settings" : "Settings for This computer",
      icon: <Preferences />,
      ...(shell.settings.client ? { run: openSettings } : { reason: "Settings are unavailable" }),
    };
    const entries: MenuEntry[] = [
      {
        label: "Add project…",
        icon: <FolderPlus />,
        ...(projectsReady
          ? { run: () => setProjectDialog({ kind: "add", host: host.id }) }
          : { reason: NOT_READY }),
      },
      {
        label: "New terminal",
        icon: <TerminalMark />,
        ...(view
          ? { reason: NEEDS_HOST_LINK }
          : { run: () => (home ? newTerminal(home) : void shell.tabs.newLocalTerminal()) }),
      },
      "sep",
    ];
    if (!view) return [...entries, settings];

    const connection = connectionOf(link);
    const disabled = connection?.kind === "disabled";
    // An SSH host keeps the port it connects on, which a group may set, even
    // while an identity still has to supply the user; formatEndpoint adds it
    // when it is not 22. Telnet's address is copied as saved.
    const user = view.target?.destination.user ?? "";
    const savedAddress = view.settings.user
      ? `${view.settings.user}@${view.address}`
      : view.address;
    const address =
      view.protocol === "telnet"
        ? savedAddress
        : formatEndpoint({ user, host: view.address, port: view.sshPort });
    // The reference's order: what to open, the connection, then the host itself
    // with Delete last. Every item has its mark, so the labels line up.
    const group = state.view.groups.find((g) => g.id === view.group);
    const deleting = state.pendingDeletes.has(view.id);
    entries.push(
      connection?.kind === "needsAttention" && connection.class === "hostKey"
        ? { label: "Review and connect", icon: <Connected />, run: () => setVerifying(view) }
        : {
            label: "Connect",
            icon: <Connected />,
            ...(disabled ? { reason: "This host is disabled" } : { run: () => onConnect(view) }),
          },
      {
        label: "Connection details…",
        icon: <Info />,
        ...(link?.kind === "status"
          ? { run: () => setFixing({ host: view, status: link }) }
          : { reason: "The connection status is not known yet" }),
      },
      { label: "Copy address", icon: <Copy />, run: () => shell.terminalTools.copyText(address) },
    );
    if (onFiles && view.protocol !== "telnet") {
      entries.push({ label: "Files", icon: <FolderOpen />, run: () => onFiles(view) });
    }
    if (view.protocol !== "telnet") {
      entries.push({
        label: "Check environment…",
        icon: <Wrench />,
        ...(disabled ? { reason: "This host is disabled" } : { run: () => setChecking(view) }),
      });
    }
    entries.push(
      "sep",
      settings,
      {
        label: "Edit host",
        icon: <Pencil />,
        ...(deleting
          ? { reason: "Deletion in progress" }
          : { run: () => shell.hostActions.openHostTools(view.id, true) }),
      },
      ...(group
        ? [
            {
              label: "Edit group",
              icon: <Layers />,
              run: () => shell.hostActions.editGroupInHostTools(group.id, view.id),
            },
          ]
        : []),
      {
        label: "Duplicate host",
        icon: <Copy />,
        run: () => {
          void store
            .duplicateHost(view.id)
            .catch((error: unknown) =>
              store.notify(`Could not duplicate ${view.label}: ${messageOf(error)}`),
            );
        },
      },
      {
        label: disabled ? "Enable host" : "Disable host",
        icon: <Power />,
        ...(shell.hostLinks && view.protocol === "ssh"
          ? {
              run: () => {
                void shell.hostLinks
                  ?.disable(view.id, !disabled)
                  .catch((error: unknown) =>
                    store.notify(`Could not change ${view.label}: ${messageOf(error)}`),
                  );
              },
            }
          : { reason: "Available for saved SSH hosts" }),
      },
      {
        label: "Delete host…",
        icon: <Trash />,
        danger: true,
        ...(deleting
          ? { reason: "Deletion in progress" }
          : { run: () => shell.hostActions.askDeleteHost(view.id) }),
      },
    );
    return entries;
  };

  const headerMenu = useMenu();
  const active = tabRefs.find((tab) => tab.id === activeTabId);
  const headerEntries: MenuEntry[] = [
    {
      label: "Search hosts",
      icon: <Search />,
      run: () => {
        // It shows because the person asked to search, so it takes the keyboard
        // once the menu has closed and handed focus back.
        flushSync(() => {
          setRegion(true);
          setSearching(true);
        });
        requestAnimationFrame(() => search.current?.focus());
      },
    },
    ...(shell.cloudMachines
      ? [{ label: "Worktree machines", icon: <Server />, run: () => setShowMachines(true) }]
      : []),
    {
      label: "Expand all",
      icon: <ExpandAll />,
      run: () => {
        setRegion(true);
        shell.tree.expandAll();
      },
    },
    {
      label: "Reveal active tab",
      icon: <Reveal />,
      ...(active ? { run: () => shell.tabs.revealTab(active.id) } : { reason: NO_OPEN_TAB }),
    },
  ];

  // O(H log H), once per Enter.
  const bestMatch = (text: string) => searchHosts(saved, text, store.groupName)[0]?.host;

  const stepHost = (id: string, delta: -1 | 1) =>
    store.stepHost(id, delta).catch((error: unknown) => {
      store.notify(`Could not save host order: ${messageOf(error)}`);
      return undefined;
    });
  const notice = state.notice && (
    <output
      className={
        phone
          ? "mx-2.5 mb-2 flex items-start gap-2 rounded-lg border border-line bg-surface-2 py-2 pr-1 pl-2.5 text-xs"
          : "tm-notice"
      }
    >
      <span className={phone ? "flex-1 pt-0.5 wrap-anywhere" : "min-w-0 flex-1 wrap-anywhere"}>
        {state.notice}
      </span>
      <IconButton
        size="sm"
        label="Dismiss"
        icon={<Close />}
        onClick={() => store.dismissNotice()}
      />
    </output>
  );

  const hostErrorOnly = state.status === "failed" && !notice && projects.status !== "failed";
  const renderDesktop = () => (
    <>
      <div ref={containerRef} className="flex min-h-0 flex-1 flex-col">
        <div
          {...(regionOpen
            ? hostsFlex
              ? { style: { flex: hostsFlex } }
              : {}
            : { style: { flex: "0 0 auto" } })}
          className="flex min-h-0 w-full flex-1 shrink-0 flex-col"
        >
          <RegionHead
            label="Hosts"
            // Every host, This computer included, whatever the search shows; none until read.
            count={state.status === "ready" ? saved.length + 1 : undefined}
            open={regionOpen}
            onToggle={toggleRegion}
          >
            <IconButton
              size="sm"
              label="Collapse all hosts and projects"
              data-tip-side="top"
              icon={<CollapseAll />}
              onClick={() => shell.tree.collapseAll()}
            />
            <IconButton
              size="sm"
              label="More host actions"
              data-tip-side="top"
              icon={<More />}
              {...headerMenu.buttonProps}
            />
            {headerMenu.at && (
              <Menu
                x={headerMenu.at.x}
                y={headerMenu.at.y}
                label="Host actions"
                items={headerEntries}
                onClose={headerMenu.close}
                opener={headerMenu.at.opener}
              />
            )}
          </RegionHead>
          {regionOpen && searchShown && (
            <div className="relative px-2.5 pb-2">
              <Search className="pointer-events-none absolute top-1/2 left-5 size-3.5 -translate-y-[calc(50%+4px)] text-faint" />
              <input
                ref={search}
                type="search"
                aria-label="Search hosts"
                placeholder="Search name, address, tag"
                value={query}
                onChange={(e) => setQuery(e.target.value)}
                onKeyDown={(e) => {
                  // The best match of what the box holds now: the list may still
                  // show an older query, as the search's update is deferred.
                  const best = e.key === "Enter" && query.trim() ? bestMatch(query) : undefined;
                  if (best) {
                    // The connect can open a prompt that takes focus before this
                    // key's default action runs; without this, Enter would land on
                    // the prompt's focused button.
                    e.preventDefault();
                    onConnect(best);
                  }
                  // Escape clears a query, then puts the field away.
                  if (e.key === "Escape") {
                    e.preventDefault();
                    if (query) setQuery("");
                    else {
                      setSearching(false);
                      focusTreeRow(e.currentTarget);
                    }
                  }
                }}
                className="tm-input !min-h-8 bg-background pl-8 text-[13px]"
              />
            </div>
          )}
          {(notice || state.status === "failed" || projects.status === "failed") && (
            <section
              className="tm-notice-stack"
              aria-label="Host notices"
              // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- scroll a long error with the keyboard when there is no action to focus
              tabIndex={hostErrorOnly ? 0 : undefined}
            >
              {notice}
              {state.status === "failed" && (
                <div role="alert" className="tm-notice tm-notice-error">
                  Saved hosts are unavailable: {state.error}. The file is left as it is.
                </div>
              )}
              {projects.status === "failed" && (
                <div className="tm-notice tm-notice-error">
                  <span role="alert" className="min-w-0 flex-1">
                    Projects are unavailable: {projects.error}
                  </span>
                  <Button size="sm" onClick={() => void shell.projects.load()}>
                    Retry
                  </Button>
                </div>
              )}
            </section>
          )}
          {state.status === "loading" && <p className="px-4 text-faint">Loading…</p>}
          {query.trim() && matches.length === 0 && (
            <p className="px-4 py-2 text-faint">No host matches.</p>
          )}
          {/* Closed, the tree stays mounted so a reveal can open the region and find its row. */}
          <div hidden={!regionOpen} className="flex min-h-0 flex-1 flex-col">
            <HostTree
              hosts={hosts}
              tagOf={tagOf}
              projects={projects.projects}
              tabs={tabRefs}
              worktrees={taskTrees}
              onOpenWorktree={openTask}
              tree={shell.tree}
              avatars={shell.avatars}
              addProject={projectsReady}
              missingReason={
                projects.status === "ready"
                  ? "The project of these tabs was removed"
                  : projects.status === "failed"
                    ? `Projects are unavailable: ${projects.error ?? "unknown error"}`
                    : "The projects are loading"
              }
              activeTab={activeTabId}
              selectedProject={pickedProject ?? active?.project ?? undefined}
              localOs={shell.localOs}
              systems={shell.hostSystems}
              renderTabIcon={(tabId) => (
                <TabAgentIcon
                  shell={shell}
                  tabId={tabId}
                  size={15}
                  fallback={<TerminalTab size={15} className="shrink-0 text-muted" />}
                />
              )}
              // The names the strip shows, repeats numbered the same way.
              titleOf={(tabId) => ({
                subscribe: shell.tabNames.subscribe,
                get title() {
                  return shell.tabNames.nameOf(tabId);
                },
                defaultTitle: "Terminal",
              })}
              onSelectProject={(project) => {
                shell.tabs.selectProject(project);
                onDone();
              }}
              onActivateTab={(tabId) => {
                shell.tabs.showTab(tabId);
                onDone();
              }}
              onNewTerminal={newTerminal}
              onAddProject={(host) => setProjectDialog({ kind: "add", host: host.id })}
              onRevealStart={() => {
                setQuery("");
                setRegion(true);
              }}
              onRevealMissed={() => store.notify(NO_TAB_ROW)}
              renderHostMenu={(host, props) => (
                <HostMenu shell={shell} host={host} items={hostMenuEntries} menu={props} />
              )}
              renderHostStatus={(host, descriptionId) =>
                shell.hostLinks && host.saved?.protocol === "ssh" ? (
                  <HostLinkStatus
                    client={shell.hostLinks}
                    id={host.saved.id}
                    name={host.label}
                    descriptionId={descriptionId}
                    onReconnect={() => {
                      if (host.saved) void reconnectHost(host.saved);
                    }}
                    onNeedsAttention={(status) => {
                      if (host.saved) setFixing({ host: host.saved, status });
                    }}
                  />
                ) : undefined
              }
              renderProjectMenu={(project, host, props) => (
                <ProjectRowMenu
                  key={project.id}
                  shell={shell}
                  project={project}
                  hostLabel={host.label}
                  menu={props}
                  onOpenTerminal={() => newTerminal(project)}
                  onRename={() => setProjectDialog({ kind: "rename", project })}
                  onWorktree={() => setTaskProject(project)}
                  onChangePath={() => setProjectDialog({ kind: "path", project })}
                  onRemove={() => setRemoving({ project, host: host.label })}
                  onShow={(view) => {
                    shell.tabs.selectProject(project);
                    shell.inspectorRequests.show(project.id, view);
                    onDone();
                  }}
                />
              )}
              renderTabMenu={(id, props, rename) => {
                const tab = tabs.find((entry) => entry.id === id);
                return (
                  tab && (
                    <Menu
                      {...props}
                      items={tabActions(shell, keymap, tab, id === maximized, rename)}
                    />
                  )
                );
              }}
              onRenameTab={(id, name, unchanged) => {
                if (!unchanged) shell.workspace.renameTab(id, name);
              }}
              onMoveHost={
                canReorder
                  ? (id, target) =>
                      store.moveHost(id, target).catch((error: unknown) => {
                        store.notify(`Could not save host order: ${messageOf(error)}`);
                        return undefined;
                      })
                  : undefined
              }
              onStepHost={canReorder ? stepHost : undefined}
              onMoveProject={
                canReorder
                  ? (id, targetId, after) =>
                      shell.projects.moveRelative(id, targetId, after).catch((error: unknown) => {
                        store.notify(`Could not save project order: ${messageOf(error)}`);
                        return undefined;
                      })
                  : undefined
              }
              onStepProject={
                canReorder
                  ? (id, delta) =>
                      shell.projects.step(id, delta).catch((error: unknown) => {
                        store.notify(`Could not save project order: ${messageOf(error)}`);
                        return undefined;
                      })
                  : undefined
              }
            />
          </div>
        </div>
        {below}
      </div>
      <div className="flex shrink-0 flex-col border-t border-line px-1.5 pt-1 pb-2">
        {/* Rows, one per action, as the rail lists them. The footer's rows come first. */}
        {footer}
        <div className="flex items-center gap-0.5">
          <Button
            size="sm"
            variant="ghost"
            icon={<Plus />}
            className={SIDEBAR_ROW_FILL}
            onClick={() => setAdding("create")}
          >
            Add host
          </Button>
        </div>
      </div>
    </>
  );

  return (
    <aside
      ref={aside}
      aria-label="Hosts"
      className="flex min-h-0 w-full flex-1 shrink-0 flex-col bg-surface-1 text-[13px]"
    >
      {phone ? (
        <>
          <label className="tm-phone-host-search">
            <Search />
            <input
              ref={search}
              type="search"
              aria-label="Search hosts"
              placeholder="Search name, address, tag"
              value={query}
              onChange={(event) => setQuery(event.currentTarget.value)}
            />
          </label>
          {query.trim() && matches.length === 0 && <p>No host matches.</p>}
          {state.status === "failed" && (
            <p role="alert">Saved hosts are unavailable: {state.error}</p>
          )}
          {state.status === "loading" && <p>Loading hosts…</p>}
          {projects.status === "failed" && (
            <p role="alert">
              Projects are unavailable: {projects.error}{" "}
              <Button onClick={() => void shell.projects.load()}>Retry</Button>
            </p>
          )}
          {notice}
          <PhoneHostCards
            shell={shell}
            hosts={hosts}
            projects={projects.projects}
            tabs={tabRefs}
            worktrees={taskTrees}
            onOpenWorktree={openTask}
            projectsReady={projectsReady}
            inspector={inspector}
            editor={editor}
            reorderAvailable={canReorder}
            onStepHost={stepHost}
            onDone={onDone}
            onHostMenu={hostMenuEntries}
            onAddProject={(host) => setProjectDialog({ kind: "add", host: host.id })}
            onAttention={(host, status) => setFixing({ host, status })}
            onReconnect={(host) => void reconnectHost(host)}
          />
        </>
      ) : (
        renderDesktop()
      )}
      {fixing && fixingStatus && (
        <HostFixDialog
          name={fixing.host.label}
          status={fixingStatus}
          onReconnect={() => hostReconnect.reconnect(fixing.host.id)}
          onVerifyIdentity={() => setVerifying(fixing.host)}
          onEditHost={() => shell.hostActions.openHostTools(fixing.host.id, true)}
          onClose={() => setFixing(undefined)}
        />
      )}
      {hostReconnect.prompt}
      {selectedTask && (
        <TaskWorktreeDetails
          key={JSON.stringify([
            selectedTask.project.id,
            selectedTask.task.path,
            selectedTask.task.identity,
          ])}
          shell={shell}
          project={selectedTask.project}
          task={selectedTask.task}
          onClose={() => setSelectedTask(undefined)}
        />
      )}
      {taskProject && (
        <TaskWorktreesDialog
          key={JSON.stringify([taskProject.id, taskProject.path])}
          project={taskProject}
          shell={shell}
          onClose={() => setTaskProject(undefined)}
          revealInTree
        />
      )}
      {showMachines && shell.cloudMachines && (
        <CloudMachinesDialog
          store={shell.cloudMachines}
          projects={projects.projects}
          listCheckouts={(id) => shell.projects.taskWorktrees(id)}
          onClose={() => setShowMachines(false)}
        />
      )}
      {removing && (
        <RemoveProjectDialog
          shell={shell}
          project={removing.project}
          host={removing.host}
          onClose={() => setRemoving(undefined)}
          onRemoved={() => {
            setRemoving(undefined);
            requestAnimationFrame(() =>
              aside.current?.querySelector<HTMLElement>('[role="treeitem"][tabindex="0"]')?.focus(),
            );
          }}
        />
      )}
      {projectDialog && (
        <ProjectDialog
          shell={shell}
          mode={projectDialog}
          onClose={() => {
            setProjectDialog(undefined);
            // A dialog opened from a menu has no opener left to go back to.
            requestAnimationFrame(() => {
              if (aside.current?.contains(document.activeElement)) return;
              aside.current?.querySelector<HTMLElement>('[role="treeitem"][tabindex="0"]')?.focus();
            });
          }}
        />
      )}
      {adding && (
        <AddHostDialog
          phone={phone}
          shell={shell}
          identities={identities}
          mode={adding}
          onClose={() => setAdding(undefined)}
          onOpened={onHostOpened}
        />
      )}
      {checking && (
        <AddHostDialog
          shell={shell}
          identities={identities}
          host={checking}
          onClose={() => setChecking(undefined)}
          onOpened={onHostOpened}
        />
      )}
      {verifying && (
        <AddHostDialog
          shell={shell}
          identities={identities}
          host={verifying}
          verifyNow
          // The host-key failure is not retried by itself: once the person
          // accepted the key and the check passed, the host's own link
          // connects again, and its panes with it. Cancel leaves it waiting.
          onVerified={() => {
            hostReconnect.reconnect(verifying.id).catch(() => {});
          }}
          onClose={() => setVerifying(undefined)}
          onOpened={onHostOpened}
        />
      )}
    </aside>
  );
}

function HostMenu({
  shell,
  host,
  items,
  menu,
}: {
  shell: Workbench;
  host: HostNode;
  items: (host: HostNode, link?: LinkView) => MenuEntry[];
  menu: Omit<ComponentProps<typeof Menu>, "items">;
}) {
  const link = useHostLink(
    shell.hostLinks,
    host.saved?.protocol === "ssh" ? host.saved.id : undefined,
  );
  return <Menu {...menu} items={items(host, link)} />;
}
