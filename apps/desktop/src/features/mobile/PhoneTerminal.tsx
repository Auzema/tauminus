// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type ReactNode,
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { flushSync } from "react-dom";
import type { GitClient, GitRefreshTriggerSpec } from "@/ipc/git.ts";
import type { ProjectView } from "@/ipc/projects.ts";
import { isRelocatedAgentPane, paneAgent } from "@/features/agents/pane-agent.ts";
import { PhoneInput } from "./PhoneInput.tsx";
import { onGitRefresh } from "@/ipc/git-refresh.ts";
import type { Workbench } from "@/app/workbench.ts";
import { IconButton } from "@/design/Button.tsx";
import { Sheet } from "@/design/Sheet.tsx";
import {
  AgentMark,
  Check,
  ChevronDown,
  File,
  Plus,
  Search,
  TerminalMark,
  WebPage,
} from "@/design/icons.tsx";
import { connectionName, connectionOf } from "@/features/hosts/host-status.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import { sessionHost } from "@/features/workspace/session-place.ts";
import { TAB_ACTIVITY_LABEL } from "@/features/workspace/tab-activity.ts";
import { HOME_PROJECT, type Tab } from "@/features/workspace/workspace.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import "./phone-terminal.css";

const noSubscribe = () => () => {};
const icons = { terminal: TerminalMark, agent: AgentMark, preview: WebPage, diff: File };

function useProjectBranch(
  git: GitClient | undefined,
  project: ProjectView | undefined,
  canReadBranch: boolean,
) {
  const [repository, setRepository] = useState<{
    project: typeof project;
    branch: string | null;
  }>();
  useEffect(() => {
    if (!git || !project || !canReadBranch) return undefined;
    let revision = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const read = (trigger: GitRefreshTriggerSpec, ticket: number) => {
      // Saved-host reads use an existing lease. An offline cache cannot confirm the branch.
      void git.status(project.id, trigger, false).then(
        (result) => {
          if (ticket === revision)
            setRepository({ project, branch: result.stale ? null : result.branch.name });
        },
        () => {
          if (ticket === revision) setRepository({ project, branch: null });
        },
      );
    };
    read("openChanges", ++revision);
    const unsubscribe = onGitRefresh((id, trigger) => {
      if (id !== project.id) return;
      const ticket = ++revision;
      clearTimeout(timer);
      timer = setTimeout(() => read(trigger, ticket), 100);
    });
    return () => {
      ++revision;
      clearTimeout(timer);
      unsubscribe();
    };
  }, [canReadBranch, git, project]);
  return canReadBranch && repository?.project === project ? repository?.branch : undefined;
}

function PaneName({
  terminal,
  number,
}: {
  terminal: TerminalController | undefined;
  number: number;
}) {
  const title = useSyncExternalStore(
    terminal?.subscribe ?? noSubscribe,
    () => terminal?.title || terminal?.defaultTitle,
  );
  const activity = useSyncExternalStore(
    terminal?.subscribe ?? noSubscribe,
    () => terminal?.getActivity() ?? "idle",
  );
  return (
    <>
      <span>
        Pane {number}
        {title ? ", " + title : ""}
      </span>
      {activity !== "idle" && <small className="shrink-0">{TAB_ACTIVITY_LABEL[activity]}</small>}
    </>
  );
}

function usePhoneTerminalPlace(shell: Workbench) {
  const { workspace } = shell;
  const { tabs, activeTabId } = useSyncExternalStore(workspace.subscribe, workspace.getSnapshot);
  const { hostLinks, pickedProject, pickedHost } = useSyncExternalStore(
    shell.subscribe,
    shell.getState,
  );
  const hosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const projects = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const active = tabs.find((tab) => tab.id === activeTabId);
  const place = active && shell.tabs.tabPlace(active);
  const project = projects.projects.find(
    (item) => item.id === (place ? place.project : pickedProject),
  );
  const terminal = active && workspace.terminal(active.focused);
  const chatOwnsInput = useSyncExternalStore(shell.chat.subscribe, () => {
    const state = active && shell.chat.snapshot(active.focused);
    return state?.view === "chat" || state?.pending === true;
  });
  const target = sessionHost(terminal?.spec);
  const tabHost = place ? place.host : project ? project.host : (pickedHost?.id ?? null);
  const host =
    hosts.view.hosts.find((item) => item.id === tabHost)?.label ??
    place?.hostLabel ??
    pickedHost?.label ??
    (tabHost === null ? "This computer" : "Saved host");
  const inputHost =
    target && (hosts.view.hosts.find((item) => item.id === target.id)?.label ?? target.label);
  const status = useSyncExternalStore(terminal?.subscribe ?? noSubscribe, () =>
    terminal?.getStatus(),
  );
  const paneLink = useSyncExternalStore(
    terminal?.subscribe ?? noSubscribe,
    () => terminal?.hostLink,
  );
  const inputLocked = useSyncExternalStore(
    terminal?.subscribe ?? noSubscribe,
    () => terminal?.inputLocked ?? false,
  );
  // A tab retains its placement while its focused pane can belong to a different host.
  const inputLink = target && connectionOf(hostLinks.get(target.id) ?? paneLink);
  const tabLink =
    tabHost === null
      ? undefined
      : (connectionOf(hostLinks.get(tabHost)) ?? (target?.id === tabHost ? inputLink : undefined));
  const state = tabLink
    ? connectionName(tabLink)
    : tabHost === null || (target?.id === tabHost && status?.kind === "running")
      ? "Connected"
      : "Connection unknown";
  const watching = useSyncExternalStore(
    terminal?.subscribe ?? noSubscribe,
    () => terminal?.getDesktopControl()?.local === false,
  );
  let lockReason: string | undefined;
  if (watching) lockReason = "Watching. Take control to send input.";
  else if (target && inputLocked) {
    if (inputLink?.kind !== "connected") lockReason = `Input locked: ${inputHost} is not connected`;
    else if (terminal?.awaitingFreshScreen)
      lockReason = `Input locked: waiting for a fresh screen from ${inputHost}`;
    else lockReason = `Input locked: the session on ${inputHost} is not ready`;
  }
  return {
    active,
    tabs,
    project,
    projects,
    host,
    tabHost,
    state,
    lockReason,
    watching,
    inputHost,
    terminal,
    chatOwnsInput,
  };
}

export function PhoneTerminalHeader({
  shell,
  git,
  onSearch,
}: {
  shell: Workbench;
  git?: GitClient | undefined;
  onSearch: () => void;
}) {
  const { active, tabs, project, host, tabHost, state } = usePhoneTerminalPlace(shell);
  const { workspace } = shell;
  const names = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getSnapshot);
  const group = active && workspace.groupKey(active);
  const visibleTabs = active ? tabs.filter((tab) => workspace.groupKey(tab) === group) : [];
  const [sheet, setSheet] = useState(false);
  const drag = useRef<{ id: number; x: number; y: number } | undefined>(undefined);
  const swiped = useRef(false);
  const canReadBranch =
    !!project?.path &&
    (project.host === null || (project.host === tabHost && state === "Connected"));
  const branch = useProjectBranch(git, project, canReadBranch);
  const title = active ? names.get(active.id) || "Terminal" : "Terminal";
  const Icon = icons[active?.kind ?? "terminal"];
  const choose = (tab: Tab, pane?: string) => {
    // Closing the sheet restores its opener. Focus the chosen pane after that cleanup.
    flushSync(() => {
      workspace.activateTab(tab.id);
      if (pane) workspace.focusPane(pane);
      setSheet(false);
    });
    shell.focusShownPane();
  };
  return (
    <>
      <div
        className="tm-phone-terminal-head"
        onPointerDown={(event) => {
          if (!event.isPrimary || event.button !== 0) return;
          swiped.current = false;
          drag.current = { id: event.pointerId, x: event.clientX, y: event.clientY };
          if (event.target instanceof Element) event.target.setPointerCapture(event.pointerId);
        }}
        onPointerCancel={() => {
          drag.current = undefined;
        }}
        onPointerUp={(event) => {
          const start = drag.current;
          if (start?.id !== event.pointerId) return;
          drag.current = undefined;
          const dx = event.clientX - start.x;
          if (Math.abs(dx) < 50 || Math.abs(dx) <= Math.abs(event.clientY - start.y)) return;
          swiped.current = true;
          const index = visibleTabs.findIndex((tab) => tab.id === active?.id);
          const next = visibleTabs[index + (dx < 0 ? 1 : -1)];
          if (next) choose(next);
        }}
        onClickCapture={(event) => {
          if (swiped.current && event.detail !== 0) {
            swiped.current = false;
            event.preventDefault();
            event.stopPropagation();
          }
        }}
      >
        <h1 className="tm-phone-tab-heading" aria-label={title}>
          <button
            className="tm-phone-tab-context"
            type="button"
            disabled={!active}
            onClick={() => setSheet(true)}
            aria-haspopup="dialog"
            aria-expanded={sheet}
          >
            <span className="tm-phone-tab-icon">
              <Icon size={18} />
            </span>
            <span className="tm-phone-tab-text">
              <strong>
                {title} <ChevronDown size={14} />
              </strong>
              <small>
                <span
                  aria-hidden="true"
                  className="tm-phone-link"
                  data-connected={state === "Connected"}
                />
                <span className="sr-only">{state}. </span>
                <span className="tm-phone-tab-place">
                  {project ? project.name + " on " : ""}
                  {host}
                </span>
                {branch && <span className="tm-phone-tab-branch">{branch}</span>}
              </small>
            </span>
          </button>
        </h1>
        <IconButton label="Search commands" icon={<Search />} onClick={onSearch} />
        <button
          className="tm-phone-tab-count"
          type="button"
          aria-label={`Show ${visibleTabs.length} ${visibleTabs.length === 1 ? "tab" : "tabs"}`}
          aria-haspopup="dialog"
          aria-expanded={sheet}
          disabled={!active}
          onClick={() => setSheet(true)}
        >
          <span>{visibleTabs.length}</span>
        </button>
        <button
          className="tm-phone-new-tab"
          type="button"
          aria-label="New tab"
          id="phone-terminal-new-tab"
          onClick={(event) => shell.tabs.openTabLauncher(event.currentTarget)}
        >
          <Plus size={20} />
        </button>
      </div>
      {sheet && active && (
        <Sheet
          side="bottom"
          label={`Tabs in ${project?.name ?? host}`}
          onClose={() => setSheet(false)}
          className="tm-phone-tabs-sheet"
        >
          <h2>Tabs in {project?.name ?? host}</h2>
          <ul>
            {visibleTabs.map((tab) => {
              const Mark = icons[tab.kind];
              const picked = tab.id === active.id;
              return (
                <li key={tab.id}>
                  <button
                    type="button"
                    aria-current={picked ? "page" : undefined}
                    onClick={() => choose(tab)}
                  >
                    <Mark size={17} />
                    <span>{names.get(tab.id) || "Terminal"}</span>
                    {picked && <Check size={16} />}
                  </button>
                  {tab.root.kind === "split" && (
                    <ul>
                      {paneIds(tab.root).map((pane, index) => (
                        <li key={pane}>
                          <button
                            type="button"
                            aria-current={picked && tab.focused === pane ? "true" : undefined}
                            onClick={() => choose(tab, pane)}
                          >
                            <TerminalMark size={15} />
                            <PaneName terminal={workspace.terminal(pane)} number={index + 1} />
                          </button>
                        </li>
                      ))}
                    </ul>
                  )}
                </li>
              );
            })}
          </ul>
        </Sheet>
      )}
    </>
  );
}

/** A composer belongs to the pane and live session that opened it. */
export function usePhoneComposer(shell: Workbench, visible: boolean) {
  const { active, terminal, lockReason, watching, chatOwnsInput } = usePhoneTerminalPlace(shell);
  const session = useSyncExternalStore(
    terminal?.subscribe ?? noSubscribe,
    () => terminal?.sessionId,
  );
  const input =
    visible &&
    !chatOwnsInput &&
    (!lockReason || watching) &&
    (active?.kind === "terminal" || active?.kind === "agent")
      ? terminal
      : undefined;
  const subscribe = useCallback(
    (listener: () => void) => {
      const subscription = input?.terminal.onWriteParsed(listener);
      return () => subscription?.dispose();
    },
    [input],
  );
  const secret = useSyncExternalStore(subscribe, () => input?.atSecretPrompt ?? false);
  const secretGrant = useSyncExternalStore(terminal?.subscribe ?? noSubscribe, () =>
    secret ? terminal?.getDesktopControl()?.revision : undefined,
  );
  const recipient =
    session === undefined || !input || secret || !!lockReason
      ? undefined
      : JSON.stringify([active?.focused, session]);
  const [open, setOpen] = useState<string>();
  return {
    composing: !!recipient && open === recipient,
    secretGrant,
    secret,
    session,
    compose: (show: boolean) => setOpen(show ? recipient : undefined),
  };
}

export function PhoneTerminalBody({
  shell,
  children,
  git,
  composer,
}: {
  shell: Workbench;
  children: ReactNode;
  git?: GitClient | undefined;
  composer: ReturnType<typeof usePhoneComposer>;
}) {
  const { active, lockReason, watching, inputHost, projects, terminal, chatOwnsInput } =
    usePhoneTerminalPlace(shell);
  const spec = terminal?.spec;
  const hostId = sessionHost(spec)?.id ?? null;
  const store = shell.agentSessions;
  const agents = useSyncExternalStore(store?.subscribe ?? noSubscribe, () => store?.getSnapshot());
  const row = active && paneAgent(shell, active.focused, "live", agents?.rows);
  const projectId = isRelocatedAgentPane(terminal, row, active?.project)
    ? (row.projectId ?? HOME_PROJECT)
    : spec?.kind === "local"
      ? spec.project
      : spec && "project" in spec && spec.project
        ? spec.project
        : active?.host === hostId && spec?.kind !== "serial"
          ? active.project
          : undefined;
  const project = projects.projects.find((p) => p.id === projectId && p.host === hostId);
  const branch = useProjectBranch(
    git,
    project,
    composer.composing && !lockReason && !!project?.path,
  );
  return (
    <>
      <div className="tm-phone-pane-slot" hidden={composer.composing} inert={composer.composing}>
        {children}
      </div>
      {terminal &&
        !chatOwnsInput &&
        active &&
        (!lockReason || (watching && composer.session !== undefined && !composer.secret)) &&
        (active.kind === "terminal" || active.kind === "agent") && (
          <PhoneInput
            key={JSON.stringify([
              active.focused,
              composer.session,
              composer.secret,
              composer.secretGrant,
            ])}
            shell={shell}
            terminal={terminal}
            tab={active}
            project={project?.name ?? (projectId === HOME_PROJECT ? "Home" : "No project")}
            uploadProject={project?.path ? project.id : undefined}
            host={inputHost ?? "This computer"}
            branch={branch}
            composing={composer.composing}
            secret={composer.secret}
            compose={composer.compose}
          />
        )}
      {lockReason && !chatOwnsInput && (!watching || composer.secret) && (
        <input
          aria-label={lockReason}
          className="tm-phone-input-locked"
          disabled
          placeholder={lockReason}
        />
      )}
    </>
  );
}
