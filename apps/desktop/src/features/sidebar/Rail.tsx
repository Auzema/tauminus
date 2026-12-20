// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useUiText } from "@/design/language.ts";
import {
  type KeyboardEvent,
  useCallback,
  useId,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import type { Workbench } from "@/app/workbench.ts";
import { IconButton } from "@/design/Button.tsx";
import { cx } from "@/design/cx.ts";
import { AgentMark, Wrench, Plus, Preferences, TerminalMark, Warning } from "@/design/icons.tsx";
import { Menu } from "@/design/Menu.tsx";
import { Reason, describedBy } from "@/design/reason.tsx";
import { hostNodes, useTabRefs } from "@/features/hosts/host-nodes.ts";
import { displayChord } from "@/features/keymap/keymap.ts";
import { indexTree } from "@/features/hosts/host-tree.ts";
import { ProjectDialog, type ProjectDialogMode } from "@/features/hosts/ProjectDialog.tsx";
import { TaskWorktreesDialog } from "@/features/hosts/TaskWorktreesDialog.tsx";
import { ProjectRowMenu, RemoveProjectDialog } from "@/features/hosts/ProjectRowMenu.tsx";
import { tabActions } from "@/features/workspace/TabActions.tsx";
import { useKeymap } from "@/app/use-keymap.ts";
import { OsMark } from "@/features/hosts/HostTree.tsx";
import { ProjectIcon } from "@/features/hosts/ProjectIcon.tsx";
import { TabAgentIcon } from "@/features/workspace/AgentTabStatus.tsx";
import { orderHosts } from "@/features/hosts/reorder.ts";
import { useOpenRow } from "@/features/agents/AgentsRegion.tsx";
import { inputCountLabel } from "@/features/agents/agents-list.ts";
import type { ProjectView } from "@/ipc/index.ts";

import { AgentsFlyout } from "./AgentsFlyout.tsx";
import { HostFlyout } from "./HostFlyout.tsx";
import { flyoutEntries, railHosts, railKey, railLabel } from "./rail.ts";

/** Why the Agents button is off when the shell has no agent sessions. */
const AGENTS_UNAVAILABLE = "Agent sessions are not available";

/** A subscribe that never calls back, for a shell with no Agents store. */
const noSubscribe = (): (() => void) => () => {};

const HOST = "[data-rail-host]";

interface RailProps {
  shell: Workbench;
}

/**
 * The sidebar as an icon rail, 60 px wide (spec 7.4-R6): a button per
 * host with projects, Agents, then Host tools,
 * Settings and Add host. A host button opens a flyout of that host's
 * projects and tabs. The host buttons are one Tab stop, moved through
 * with Up, Down, Home and End. O(H + P + T) per change of the hosts,
 * projects or tabs.
 */
export function Rail({ shell }: RailProps) {
  const t = useUiText();
  const keymap = useKeymap(shell);
  const hostsState = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const projects = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const { activeTabId, tabs } = useSyncExternalStore(
    shell.workspace.subscribe,
    shell.workspace.getSnapshot,
  );
  const { maximized, pickedProject, pickedHost, hostTools } = useSyncExternalStore(
    shell.subscribe,
    shell.getState,
  );
  // The shown names; read per tab, so the flyout follows a retitle.
  const names = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getSnapshot);
  const { tabRefs, hostLabels } = useTabRefs(shell);
  const { hosts: saved, order: hostOrder } = hostsState.view;

  const index = useMemo(() => indexTree(projects.projects, tabRefs), [projects.projects, tabRefs]);
  const hosts = useMemo(
    () =>
      railHosts(
        hostNodes({
          local: true,
          listed: orderHosts(saved, hostOrder),
          saved,
          tabs: tabRefs,
          hostLabels,
          state: { status: hostsState.status, error: hostsState.error },
          unlisted: true,
        }),
        index,
      ),
    [saved, hostOrder, tabRefs, hostLabels, hostsState.status, hostsState.error, index],
  );

  // The host of what the work area shows: the active tab's, else the picked project's or host's.
  const active = tabRefs.find((tab) => tab.id === activeTabId);
  const picked = projects.projects.find((p) => p.id === pickedProject);
  const currentKey = active
    ? (active.host ?? "")
    : picked
      ? (picked.host ?? "")
      : pickedHost
        ? pickedHost.id
        : undefined;

  const [taskProject, setTaskProject] = useState<ProjectView>();
  const [removing, setRemoving] = useState<{ project: ProjectView; host: string }>();
  const [editing, setEditing] = useState<ProjectDialogMode>();
  const [fly, setFly] = useState<{ key: string; opener: HTMLElement } | null>(null);
  // The button whose flyout is open, read when it closes.
  const opener = useRef<HTMLElement | null>(null);
  const [focusKey, setFocusKey] = useState<string | undefined>();
  const list = useRef<HTMLUListElement>(null);
  const flyHost = fly ? hosts.find((host) => railKey(host) === fly.key) : undefined;
  // A host that leaves the rail, such as a deleted one whose tabs all
  // closed, takes its flyout with it, so it does not come back with the host.
  if (fly && !flyHost) setFly(null);

  // The Agents flyout, beside the Agents button; never open with a host flyout.
  const [agentsFly, setAgentsFly] = useState<{ opener: HTMLElement } | null>(null);
  const agentsFlyRef = useRef<HTMLElement | null>(null);
  const agentsReasonId = useId();
  const agentsSnapshot = useSyncExternalStore(shell.agentSessions?.subscribe ?? noSubscribe, () =>
    shell.agentSessions?.getSnapshot(),
  );
  const needsInput = agentsSnapshot?.needsInput ?? 0;
  const agentsLabel = needsInput > 0 ? `Agents, ${inputCountLabel(needsInput)}` : "Agents";

  const close = useCallback((refocus: boolean) => {
    const was = opener.current;
    opener.current = null;
    setFly(null);
    if (refocus && was?.isConnected) was.focus();
  }, []);
  const closeAgents = useCallback((refocus: boolean) => {
    const was = agentsFlyRef.current;
    agentsFlyRef.current = null;
    setAgentsFly(null);
    if (refocus && was?.isConnected) was.focus();
  }, []);
  // The Agents row open lives in the rail, so closing the flyout mid-scan
  // does not drop the attach or the Herdr confirm dialog with it.
  const agentsRow = useOpenRow(shell, () => closeAgents(false));
  const focusFirst = useCallback(() => {
    const hostList = list.current;
    if (!hostList) return;
    // Losing a scrolled-out opener must not pull the host list back to the top.
    const bounds = hostList.getBoundingClientRect();
    const buttons = Array.from(hostList.querySelectorAll<HTMLElement>(HOST));
    const visible = buttons.find((button) => {
      const box = button.getBoundingClientRect();
      return box.top >= bounds.top && box.bottom <= bounds.bottom;
    });
    (visible ?? buttons[0])?.focus({ preventScroll: true });
  }, []);

  const rovingKey =
    focusKey !== undefined && hosts.some((host) => railKey(host) === focusKey)
      ? focusKey
      : hosts[0] && railKey(hosts[0]);

  const onHostKey = (e: KeyboardEvent<HTMLButtonElement>) => {
    const buttons = Array.from(list.current?.querySelectorAll<HTMLElement>(HOST) ?? []);
    const i = buttons.findIndex((b) => b === document.activeElement);
    if (i < 0 || buttons.length === 0) return;
    const to =
      e.key === "ArrowDown"
        ? (i + 1) % buttons.length
        : e.key === "ArrowUp"
          ? (i - 1 + buttons.length) % buttons.length
          : e.key === "Home"
            ? 0
            : e.key === "End"
              ? buttons.length - 1
              : undefined;
    if (to === undefined) return;
    e.preventDefault();
    const next = buttons[to];
    setFocusKey(next?.dataset["railHost"]);
    next?.focus();
  };

  const settingsReason = shell.commands.unavailableReason("app.settings");
  const settingsChord = keymap.chords("app.settings")[0];
  const showLabels = useSyncExternalStore(
    shell.settings.subscribeApp,
    () => shell.settings.railLabels,
  );

  const pickProject = (project: ProjectView) => {
    const was = opener.current;
    close(false);
    shell.tabs.selectProject(project);
    // A project with no tab shows its empty state; the keyboard stays on the rail.
    if (!shell.workspace.activeTab) was?.focus();
  };

  return (
    <nav aria-label="Hosts (collapsed)" className={cx("tm-rail", !showLabels && "no-labels")}>
      {projects.status === "loading" && <output className="sr-only">Projects are loading</output>}
      {projects.status === "failed" && (
        <IconButton
          label={`Projects are unavailable: ${projects.error ?? "unknown error"}. Retry`}
          icon={<Warning className="text-error" />}
          className="tm-rail-btn"
          onClick={() => void shell.projects.load()}
        />
      )}
      <ul ref={list} aria-label="Hosts with projects" className="tm-rail-hosts">
        {hosts.map((host) => {
          const key = railKey(host);
          const open = fly?.key === key;
          const current = currentKey === key;
          const label = railLabel(host);
          return (
            <li key={key} className="contents">
              <button
                type="button"
                data-rail-host={key}
                tabIndex={key === rovingKey ? 0 : -1}
                aria-label={label}
                // The name shows on the rail; the tooltip gives the whole label.
                data-tip={label}
                aria-haspopup="dialog"
                aria-expanded={open}
                aria-current={current ? "true" : undefined}
                data-status={
                  host.gone !== undefined ? "gone" : host.id === null ? "local" : "unknown"
                }
                className={cx(
                  "tm-rail-host",
                  current && "is-current",
                  open && "is-open",
                  host.prod && "is-prod",
                )}
                onFocus={() => setFocusKey(key)}
                onKeyDown={onHostKey}
                onClick={(e) => {
                  if (open) {
                    close(false);
                    return;
                  }
                  closeAgents(false);
                  opener.current = e.currentTarget;
                  setFly({ key, opener: e.currentTarget });
                }}
              >
                <span className="tm-rail-ico">
                  {host.gone !== undefined ? (
                    <Warning className="text-error" />
                  ) : (
                    <OsMark host={host} localOs={shell.localOs} systems={shell.hostSystems} />
                  )}
                  {host.id !== null && <span className="tm-rail-dot" aria-hidden="true" />}
                </span>
                <span className="tm-rail-name" aria-hidden="true">
                  {host.id === null ? "Local" : host.label}
                </span>
              </button>
            </li>
          );
        })}
      </ul>
      <button
        type="button"
        className="tm-icon-btn tm-rail-btn tm-rail-agents"
        aria-label={agentsLabel}
        aria-haspopup="dialog"
        aria-expanded={agentsFly !== null}
        aria-disabled={!shell.agentSessions || undefined}
        aria-describedby={describedBy(undefined, !shell.agentSessions ? agentsReasonId : undefined)}
        data-reason={shell.agentSessions ? undefined : AGENTS_UNAVAILABLE}
        onClick={(e) => {
          if (!shell.agentSessions) return;
          if (agentsFly) {
            closeAgents(false);
            return;
          }
          close(false);
          agentsFlyRef.current = e.currentTarget;
          setAgentsFly({ opener: e.currentTarget });
        }}
      >
        <span className="tm-rail-ico">
          <AgentMark />
          {needsInput > 0 && (
            <span className="tm-rail-badge" aria-hidden="true">
              {needsInput > 99 ? "99+" : needsInput}
            </span>
          )}
        </span>
        <span className="tm-rail-name" aria-hidden="true">
          Agents
        </span>
      </button>
      {!shell.agentSessions && <Reason id={agentsReasonId}>{AGENTS_UNAVAILABLE}</Reason>}
      <div className="tm-rail-bottom">
        <IconButton
          label="Host tools"
          icon={<Wrench />}
          className="tm-rail-btn"
          aria-haspopup="dialog"
          aria-expanded={hostTools !== undefined}
          onClick={() => shell.hostActions.openHostTools(currentKey || null)}
        />
        <IconButton
          label={t("Settings")}
          icon={<Preferences />}
          className="tm-rail-btn"
          {...(settingsReason ? { disabled: true, reason: settingsReason } : {})}
          {...(settingsChord ? { kbd: displayChord(settingsChord, shell.platform) } : {})}
          onClick={() => shell.commands.run("app.settings")}
        />
        <IconButton
          id="rail-add-host"
          data-restore-on-remount=""
          label="Add host"
          icon={<Plus />}
          className="tm-rail-btn"
          onClick={() => shell.hostActions.addHost()}
        />
      </div>
      {fly && flyHost && (
        <HostFlyout
          key={fly.key}
          host={flyHost}
          opener={fly.opener}
          entries={flyoutEntries(index, flyHost)}
          activeTab={activeTabId}
          selectedProject={pickedProject ?? active?.project ?? undefined}
          projectsNote={
            projects.status === "loading"
              ? "Projects are loading"
              : projects.status === "failed"
                ? `Projects are unavailable: ${projects.error ?? "unknown error"}`
                : undefined
          }
          titleOf={(tabId) => names.get(tabId) ?? ""}
          hostMark={<OsMark host={flyHost} localOs={shell.localOs} systems={shell.hostSystems} />}
          renderProjectIcon={(project) => (
            <ProjectIcon store={shell.avatars} id={project.id} path={project.path} />
          )}
          renderTabIcon={(tabId) => (
            <TabAgentIcon
              shell={shell}
              tabId={tabId}
              fallback={<TerminalMark className="shrink-0 text-muted" />}
            />
          )}
          onPickProject={pickProject}
          onPickTab={(tabId) => {
            close(false);
            shell.tabs.showTab(tabId);
          }}
          renderProjectMenu={(project, menu) => (
            <ProjectRowMenu
              key={project.id}
              shell={shell}
              project={project}
              hostLabel={flyHost.label}
              menu={menu}
              onOpenTerminal={() => {
                if (shell.tabs.newTerminalIn(project).ok) close(false);
              }}
              onRename={() => {
                close(true);
                setEditing({ kind: "rename", project });
              }}
              onChangePath={() => {
                close(true);
                setEditing({ kind: "path", project });
              }}
              onWorktree={() => setTaskProject(project)}
              onRemove={() => {
                close(true);
                setRemoving({ project, host: flyHost.label });
              }}
            />
          )}
          renderTabMenu={(id, props, rename) => {
            const tab = tabs.find((entry) => entry.id === id);
            return (
              tab && (
                <Menu {...props} items={tabActions(shell, keymap, tab, id === maximized, rename)} />
              )
            );
          }}
          onRenameTab={(id, name) => shell.workspace.renameTab(id, name)}
          onPin={() => {
            close(false);
            // The rail goes away with the flyout's button: the tree's search takes the keyboard.
            shell.windowLayout.showTree(true);
          }}
          onClose={close}
          onFocusLost={focusFirst}
        />
      )}
      {agentsFly && shell.agentSessions && (
        <AgentsFlyout
          store={shell.agentSessions}
          shell={shell}
          opener={agentsFly.opener}
          open={(target) => void agentsRow.open(target)}
          opening={agentsRow.opening}
          needsInput={needsInput}
          onPin={() => {
            closeAgents(false);
            // The rail goes away with the flyout's button: the tree's search takes the keyboard.
            shell.windowLayout.showTree(true);
            shell.agentSessions?.setCollapsed(false);
          }}
          onClose={closeAgents}
        />
      )}
      {agentsRow.dialog}
      {editing && (
        <ProjectDialog shell={shell} mode={editing} onClose={() => setEditing(undefined)} />
      )}
      {taskProject && (
        <TaskWorktreesDialog
          key={JSON.stringify([taskProject.id, taskProject.path])}
          shell={shell}
          project={taskProject}
          onClose={() => setTaskProject(undefined)}
        />
      )}
      {removing && (
        <RemoveProjectDialog
          shell={shell}
          project={removing.project}
          host={removing.host}
          onClose={() => setRemoving(undefined)}
          onRemoved={() => setRemoving(undefined)}
        />
      )}
    </nav>
  );
}
