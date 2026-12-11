// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useId, useMemo, useRef, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { Pill } from "@/design/Pill.tsx";
import { IconButton } from "@/design/Button.tsx";
import {
  ChevronRight,
  Folder,
  HerdrMark,
  Layers,
  More,
  Plus,
  TerminalMark,
} from "@/design/icons.tsx";
import type { MenuEntry } from "@/design/Menu.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Inspector } from "@/features/inspector/Inspector.tsx";
import type { InspectorStore } from "@/features/inspector/inspector-store.ts";
import type { EditorStore } from "@/features/editor/editor-store.ts";
import { Sheet } from "@/design/Sheet.tsx";
import { OsMark, PLACE_LABEL } from "@/features/hosts/HostTree.tsx";
import { HostLinkStatus, useHostLink } from "@/features/hosts/HostLinkStatus.tsx";
import type { HostStatusView } from "@/features/hosts/host-status.ts";
import { ProjectIcon } from "@/features/hosts/ProjectIcon.tsx";
import {
  indexTree,
  projectsOf,
  tabsOf,
  type HostNode,
  type ProjectWorktrees,
  type TabRef,
  type TreeIndex,
} from "@/features/hosts/host-tree.ts";
import { hostKey, projectKey } from "@/features/hosts/tree-state.ts";
import { isSpaceProject } from "@/features/hosts/session-rows.ts";
import type { HostView, LinkView, ProjectView } from "@/ipc/index.ts";
import type { TaskWorktreeView } from "@/ipc/projects.ts";
import "./phone-hosts.css";

type ProjectScreen = "Files" | "Changes";

interface Actions {
  shell: Workbench;
  worktrees: ProjectWorktrees;
  onOpenWorktree: (project: ProjectView, task: TaskWorktreeView) => void;
  onHostMenu: (host: HostNode, link?: LinkView) => MenuEntry[];
  onAddProject: (host: HostNode) => void;
  onReconnect: (host: HostView) => void;
  onAttention: (host: HostView, status: HostStatusView) => void;
  openProjectScreen: (project: ProjectView, screen: ProjectScreen) => void;
  inspectorAvailable: boolean;
  reorderAvailable: boolean;
  onStepHost: (id: string, delta: -1 | 1) => Promise<unknown>;
  projectsReady: boolean;
  onDone: () => void;
}

function ActionSheet({
  title,
  entries,
  close,
}: {
  title: string;
  entries: MenuEntry[];
  close: () => void;
}) {
  return (
    <Sheet className="tm-phone-host-actions" label={title} onClose={close}>
      <h2>{title}</h2>
      {entries.flatMap((entry) => {
        if (entry === "sep" || "heading" in entry) return [];
        return [
          <button
            key={entry.label}
            type="button"
            aria-disabled={!entry.run || undefined}
            className={entry.danger ? "text-error" : undefined}
            onClick={() => {
              if (entry.run) {
                close();
                entry.run();
              }
            }}
          >
            {entry.icon}
            <span>
              {entry.label}
              {entry.reason && <small>{entry.reason}</small>}
            </span>
          </button>,
        ];
      })}
    </Sheet>
  );
}

function PhoneTab({ tab, shell, done }: { tab: TabRef; shell: Workbench; done: () => void }) {
  const name = useSyncExternalStore(shell.tabNames.subscribe, () => shell.tabNames.nameOf(tab.id));
  return (
    <button
      className="tm-phone-host-tab"
      type="button"
      aria-current={shell.workspace.activeTab?.id === tab.id ? "page" : undefined}
      onClick={() => {
        shell.tabs.showTab(tab.id);
        done();
      }}
    >
      <TerminalMark />
      {name || "Terminal"}
    </button>
  );
}

function PhoneHostCard({
  host,
  index,
  sessionTabs,
  actions,
  moveUp,
  moveDown,
}: {
  host: HostNode;
  index: TreeIndex;
  sessionTabs: ReadonlySet<string>;
  actions: Actions;
  moveUp: boolean;
  moveDown: boolean;
}) {
  const { shell } = actions;
  const descriptionId = useId();
  const open = useSyncExternalStore(shell.tree.subscribe, shell.tree.getSnapshot);
  const expanded = open.isOpen(hostKey(host.id));
  const projects = projectsOf(index, host.id);
  const [menu, setMenu] = useState<"host" | ProjectView>();
  const link = useHostLink(
    shell.hostLinks,
    menu === "host" && host.saved?.protocol === "ssh" ? host.saved.id : undefined,
  );
  const hold = useRef<ReturnType<typeof setTimeout>>(undefined);
  const origin = useRef({ x: 0, y: 0 });
  const fired = useRef(false);
  const stopHold = () => clearTimeout(hold.current);
  useEffect(() => () => clearTimeout(hold.current), []);
  const saved = host.saved;
  const user = saved?.target?.destination.user || saved?.settings.user;
  const address = saved
    ? user
      ? `${user}@${saved.address}`
      : saved.address
    : (host.gone ?? shell.localOs);
  const canEdit = !host.gone;
  const step = (delta: -1 | 1) => {
    if (host.id === null) return;
    void actions.onStepHost(host.id, delta);
  };
  const move = (label: string, allowed: boolean, delta: -1 | 1): MenuEntry => ({
    label,
    ...(!actions.reorderAvailable
      ? { reason: "Clear the search to reorder hosts" }
      : allowed
        ? { run: () => step(delta) }
        : { reason: delta === -1 ? "Already first" : "Already last" }),
  });
  const currentProject =
    typeof menu === "object" && projects.find((project) => project.id === menu.id);
  return (
    <section className="tm-phone-host-card" aria-label={host.label}>
      <div className="tm-phone-host-heading">
        <button
          type="button"
          className="tm-phone-host-toggle"
          aria-label={`${expanded ? "Hide" : "Show"} projects on ${host.label}`}
          aria-describedby={
            host.guarded
              ? `${descriptionId}-prod ${descriptionId}-address`
              : `${descriptionId}-address`
          }
          aria-expanded={expanded}
          onPointerDown={(event) => {
            if (event.button !== 0 || !event.isPrimary || !canEdit) return;
            stopHold();
            fired.current = false;
            origin.current = { x: event.clientX, y: event.clientY };
            hold.current = setTimeout(() => {
              fired.current = true;
              setMenu("host");
            }, 500);
          }}
          onPointerMove={(event) => {
            if (Math.hypot(event.clientX - origin.current.x, event.clientY - origin.current.y) > 10)
              stopHold();
          }}
          onPointerUp={stopHold}
          onPointerCancel={stopHold}
          onPointerLeave={stopHold}
          onContextMenu={(event) => {
            if (canEdit) {
              event.preventDefault();
              stopHold();
              fired.current = true;
              setMenu("host");
            }
          }}
          onClick={(event) => {
            if (event.detail > 0 && fired.current) {
              fired.current = false;
              return;
            }
            shell.tree.toggle(hostKey(host.id));
          }}
        >
          <span className="tm-phone-host-tile">
            <OsMark host={host} localOs={shell.localOs} systems={shell.hostSystems} />
          </span>
          <span className="tm-phone-host-title">
            <strong>
              {host.label}
              {host.guarded && (
                <Pill tone="prod">
                  <span id={`${descriptionId}-prod`}>prod</span>
                </Pill>
              )}
            </strong>
            <small id={`${descriptionId}-address`}>{address}</small>
          </span>
          <ChevronRight size={16} className={expanded ? "rotate-90" : ""} />
        </button>
        {saved && shell.hostLinks && saved.protocol === "ssh" ? (
          <HostLinkStatus
            id={saved.id}
            name={saved.label}
            descriptionId={`ph-status-${saved.id}`}
            client={shell.hostLinks}
            onReconnect={() => actions.onReconnect(saved)}
            onNeedsAttention={(status) => actions.onAttention(saved, status)}
          />
        ) : (
          <span className="tm-phone-host-dot" data-connected={host.id === null}>
            <span className="tm-sr">
              {host.id === null ? "Connected" : "Connection status unknown"}
            </span>
          </span>
        )}
        {canEdit && (
          <IconButton
            label={`More actions for ${host.label}`}
            icon={<More />}
            onClick={() => setMenu("host")}
          />
        )}
      </div>
      {expanded && (
        <div className="tm-phone-host-projects">
          {projects.map((project) => {
            const tabs = tabsOf(index, project);
            const canHaveWorktrees =
              project.host === null && !project.home && !isSpaceProject(project.id);
            const tasks = actions.worktrees.get(project.id);
            const projectOpen = open.isOpen(projectKey(project.id));
            return (
              <div key={project.id}>
                <div className="tm-phone-host-project">
                  <button
                    type="button"
                    className="tm-phone-project-pick"
                    onClick={() => {
                      if (isSpaceProject(project.id)) {
                        shell.tree.toggle(projectKey(project.id));
                        return;
                      }
                      shell.tabs.selectProject(project);
                      actions.onDone();
                    }}
                  >
                    <ProjectIcon store={shell.avatars} id={project.id} path={project.path} />
                    <span>{project.name}</span>
                    {project.origin.kind === "herdr" && (
                      <span>
                        <span className="tm-sr">From Herdr</span>
                        <HerdrMark />
                      </span>
                    )}
                    {tabs.some((tab) => sessionTabs.has(tab.id)) && (
                      <span>
                        <span className="tm-sr">Has tmux tabs</span>
                        <Layers />
                      </span>
                    )}
                  </button>
                  {(tabs.length > 0 || canHaveWorktrees) && (
                    <IconButton
                      label={`${projectOpen ? "Hide" : "Show"} ${canHaveWorktrees ? "tabs and worktrees" : "tabs"} in ${project.name}`}
                      aria-expanded={projectOpen}
                      icon={<ChevronRight className={projectOpen ? "rotate-90" : ""} />}
                      onClick={() => shell.tree.toggle(projectKey(project.id))}
                    />
                  )}
                  {!isSpaceProject(project.id) && (
                    <IconButton
                      label={`More actions for ${project.name}`}
                      icon={<More />}
                      onClick={() => setMenu(project)}
                    />
                  )}
                </div>
                {projectOpen &&
                  tabs.map((tab) => (
                    <PhoneTab key={tab.id} tab={tab} shell={shell} done={actions.onDone} />
                  ))}
                {projectOpen &&
                  tasks?.map((task) => (
                    <button
                      key={task.path}
                      type="button"
                      className="tm-phone-host-tab"
                      onClick={() => actions.onOpenWorktree(project, task)}
                    >
                      <Folder /> {task.branch}
                    </button>
                  ))}
              </div>
            );
          })}
          {!projects.length && actions.projectsReady && (
            <div className="tm-phone-host-empty">
              No projects on {host.label}
              {canEdit && (
                <button type="button" onClick={() => actions.onAddProject(host)}>
                  Add project
                </button>
              )}
            </div>
          )}
          {(["none", "missing"] as const).map((kind) => {
            const tabs = index.places[kind].get(host.id ?? "");
            return (
              tabs && (
                <div key={kind}>
                  <small>{PLACE_LABEL[kind]}</small>
                  {tabs.map((tab) => (
                    <PhoneTab key={tab.id} tab={tab} shell={shell} done={actions.onDone} />
                  ))}
                </div>
              )
            );
          })}
        </div>
      )}
      {menu === "host" && canEdit && (
        <ActionSheet
          title={`Actions for ${host.label}`}
          close={() => setMenu(undefined)}
          entries={[
            ...actions.onHostMenu(host, link),
            ...(saved ? [move("Move up", moveUp, -1), move("Move down", moveDown, 1)] : []),
          ]}
        />
      )}
      {currentProject && (
        <ActionSheet
          title={`Actions for ${currentProject.name}`}
          close={() => setMenu(undefined)}
          entries={(["Files", "Changes"] as const).map((screen) => {
            const icon = screen === "Files" ? <Folder /> : <Layers />;
            return actions.inspectorAvailable
              ? {
                  label: screen,
                  icon,
                  run: () => actions.openProjectScreen(currentProject, screen),
                }
              : { label: screen, icon, reason: "Project Inspector is unavailable" };
          })}
        />
      )}
    </section>
  );
}

export function PhoneHostCards({
  hosts,
  projects,
  tabs,
  sessionTabs,
  inspector,
  editor,
  ...actions
}: Omit<Actions, "openProjectScreen" | "inspectorAvailable"> & {
  inspector: InspectorStore | undefined;
  editor: EditorStore | undefined;
  hosts: readonly HostNode[];
  projects: readonly ProjectView[];
  tabs: readonly TabRef[];
  sessionTabs: ReadonlySet<string>;
}) {
  const [phoneView, setPhoneView] = useState<{
    id: string;
    host: string | null;
    screen: ProjectScreen;
  }>();
  const phoneProject =
    phoneView &&
    projects.find((project) => project.id === phoneView.id && project.host === phoneView.host);
  const cardActions: Actions = {
    ...actions,
    inspectorAvailable: inspector !== undefined,
    openProjectScreen: (project, screen) =>
      setPhoneView({ id: project.id, host: project.host, screen }),
  };
  const index = useMemo(() => indexTree(projects, tabs), [projects, tabs]);
  const saved = hosts.filter((host) => host.saved);
  return (
    <div className="tm-phone-host-cards">
      {hosts.map((host) => (
        <PhoneHostCard
          key={hostKey(host.id)}
          host={host}
          index={index}
          sessionTabs={sessionTabs}
          actions={cardActions}
          moveUp={host !== saved[0]}
          moveDown={host !== saved.at(-1)}
        />
      ))}
      <button
        type="button"
        className="tm-phone-host-add"
        onClick={() => actions.shell.hostActions.addHost()}
      >
        <Plus />
        Add host
      </button>
      {phoneView && inspector && (
        <Dialog
          title={phoneView.screen}
          className="tm-phone-host-page"
          backLabel="Back to Hosts"
          onClose={() => setPhoneView(undefined)}
        >
          {phoneProject ? (
            <Inspector
              key={phoneProject.id}
              store={inspector}
              project={phoneProject}
              shell={actions.shell}
              visible
              {...(editor && { editor })}
              screenTab={phoneView.screen === "Files" ? "files" : "changes"}
              onOpenFile={() => {
                actions.shell.tabs.selectProject(phoneProject);
                setPhoneView(undefined);
                actions.onDone();
              }}
            />
          ) : (
            <p>This project is no longer available.</p>
          )}
        </Dialog>
      )}
    </div>
  );
}
