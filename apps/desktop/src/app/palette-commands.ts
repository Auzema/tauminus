// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { formatEndpoint } from "@/features/ssh/destination.ts";
import { labelsOf, type OpenRow } from "@/features/agents/AgentsRegion.tsx";
import { type AgentsSnapshot, reportedInputLabel } from "@/features/agents/agents-store.ts";
import { cliName } from "@/features/agents/agents-list.ts";
import { agentKeyId } from "@/ipc/agents.ts";
import { snippetTitle } from "@/features/snippets/snippets-store.ts";
import type { Tab } from "@/features/workspace/workspace.ts";
import type { HostView, ProjectView, SnippetView } from "@/ipc/index.ts";

import type { Command } from "./commands.ts";
import { type Workbench } from "@/app/workbench.ts";
import { type PaletteScope } from "@/app/window-state.ts";
import { specFor } from "@/features/workspace/session-place.ts";

export function paletteCommands(
  shell: Workbench,
  scope: PaletteScope,
  tabs: readonly Tab[],
  hosts: readonly HostView[],
  projects: readonly ProjectView[],
  names: ReadonlyMap<string, string>,
  snippets: readonly SnippetView[],
  openAgent?: (target: OpenRow) => void,
  agentList: AgentsSnapshot | undefined = shell.agentSessions?.getSnapshot(),
  worktrees?: { selectedProject: ProjectView | undefined; open: (project: ProjectView) => void },
): Command[] {
  const hostNames = new Map(hosts.map((host) => [host.id, host.label]));
  const projectsById = new Map(projects.map((project) => [project.id, project]));
  const openTabs = tabs.map((tab): Command => {
    const label = names.get(tab.id) ?? "Terminal";
    const place = shell.tabs.tabPlace(tab);
    const host =
      place.host === null
        ? "This computer"
        : (hostNames.get(place.host) ?? place.hostLabel ?? "Saved host");
    const project = place.project === null ? undefined : projectsById.get(place.project);
    const folder = project?.host === place.host ? project.path || project.name : undefined;
    return {
      id: `nav.tab.${tab.id}`,
      group: "Project & sessions",
      label,
      target: folder ? `${folder} on ${host}` : host,
      keywords: ["tab", "session", `go to ${label}`, ...(tab.kind === "agent" ? ["agent"] : [])],
      run: () => shell.tabs.showTabFromPalette(tab.id),
    };
  });
  const savedProjects = projects.map((project): Command => {
    const host =
      project.host === null ? "This computer" : (hostNames.get(project.host) ?? "Saved host");
    return {
      id: `nav.project.${project.id}`,
      group: "Project & sessions",
      label: project.name,
      target: project.path ? `${project.path} on ${host}` : host,
      keywords: ["project", "folder"],
      available: () => (project.hostKnown ? undefined : "This project's saved host was removed"),
      run: () => shell.tabs.selectProject(project),
    };
  });
  if (scope === "projects") return [...openTabs, ...savedProjects];

  const selectedProject = worktrees?.selectedProject;

  const labels = labelsOf(
    shell.hosts.getSnapshot(),
    shell.projects.getSnapshot(),
    shell.inventory?.getSnapshot(),
  );
  const listedAgents = new Set<string>();
  const agents = openAgent
    ? (agentList?.rows ?? []).map((row): Command => {
        const id = agentKeyId(row.key);
        listedAgents.add(id);
        const listed = labels.session(row);
        const plain = shell.agentActivity.plainAgentPane(row.key);
        const session = listed?.name ?? (plain && names.get(plain.tab.id)) ?? row.key.runtimeId;
        const project = labels.project(row, listed);
        const host = labels.host(row.key.hostId);
        const place = project ? `${project} on ${host}` : host;
        return {
          id: `nav.agent.${id}`,
          group: "Project & sessions",
          label: session,
          target: place,
          keywords: ["agent", "session", cliName(row.cli), row.cli ?? "", session],
          run: () => openAgent({ row, session, place }),
        };
      })
    : [];
  return [
    ...shell.commands
      .list()
      .filter(
        ({ id }) => !["palette.open", "hosts.importMobaXterm", "hosts.importPutty"].includes(id),
      ),
    ...(worktrees
      ? [
          {
            id: "project.createTaskWorktree",
            group: "Project & sessions" as const,
            label: "Create task worktree…",
            keywords: ["git", "branch", "checkout", "new worktree"],
            ...(selectedProject ? { target: selectedProject.name } : {}),
            available: () =>
              selectedProject &&
              !selectedProject.home &&
              shell.tabs.selectedProject() === selectedProject
                ? undefined
                : "Select a saved project to create a task worktree.",
            run: () => {
              if (selectedProject) worktrees.open(selectedProject);
            },
          },
        ]
      : []),
    {
      id: "attention.needsInput",
      group: "Navigate",
      label: "Needs input",
      keywords: ["attention", "waiting", "agents"],
      target: reportedInputLabel(agentList),
      run: () => shell.agentActivity.setNeedsInputOpen(true),
    },
    ...openTabs,
    ...savedProjects,
    ...agents,
    ...(shell.preflight
      ? [
          { host: null, label: "This computer" },
          ...hosts
            .filter((host) => host.protocol === "ssh")
            .map((host) => ({ host: host.id, label: host.label })),
        ].map(({ host, label }): Command => ({
          id: `preflight.run.${host ?? "local"}`,
          group: "Host tools",
          label: `Check environment on ${label}`,
          keywords: ["preflight", "shells", "agents", "runtimes"],
          run: () => shell.hostActions.checkEnvironment(host, label),
        }))
      : []),
    ...hosts.map((host): Command => ({
      id: `nav.host.${host.id}`,
      group: "Host tools",
      label: `Connect to ${host.label}`,
      target: host.target ? formatEndpoint(host.target.destination) : host.address,
      keywords: ["saved host", host.label],
      available: () => {
        const spec = specFor(host);
        return typeof spec === "string" ? spec : undefined;
      },
      run: () => {
        shell.tabs.connectHost(host);
      },
    })),
    // Attach the scanned runtime identity in its project when one was confirmed.
    ...hosts.flatMap((host) =>
      (shell.inventory?.state(host.id).view?.sessions ?? [])
        .filter(
          (session) =>
            session.runtime === "tmux" &&
            !listedAgents.has(
              agentKeyId({
                hostId: host.id,
                instance: session.instance,
                runtimeId: session.id,
              }),
            ),
        )
        .map((session): Command => ({
          id: `runtime.attach.${host.id}.${session.id}`,
          group: "Project & sessions",
          label: `Attach tmux session ${session.name}`,
          target: host.label,
          keywords: ["tmux", "session", "attach", session.name, host.label],
          run: () => {
            const placement = shell.inventory
              ?.state(host.id)
              .view?.sessions.find(
                (current) => current.instance === session.instance && current.id === session.id,
              )?.placement;
            const project =
              placement?.kind === "project" && placement.confirmed
                ? shell.projects
                    .getSnapshot()
                    .projects.find((p) => p.host === host.id && p.id === placement.projectId)
                : undefined;
            shell.tabs.attachRuntimeSession(
              host.id,
              { instance: session.instance, runtimeId: session.id },
              session.witness ?? 0,
              project ? { host: host.id, project: project.id, kind: "terminal" } : undefined,
            );
          },
        })),
    ),
    ...snippets.map((snippet): Command => ({
      id: `snippet.run.${snippet.id}`,
      group: "Terminal & agents",
      label: `Run snippet: ${snippet.name}`,
      ...(snippet.folder ? { target: snippet.folder } : {}),
      keywords: ["snippet", `run snippet: ${snippetTitle(snippet)}`],
      available: () =>
        shell.activeController() ? undefined : "Open a terminal to run a snippet in",
      run: () => shell.terminalTools.chooseSnippet(snippet.id),
    })),
    ...hosts.flatMap((host) =>
      host.forwards.flatMap((rule): Command[] => {
        const id = rule.id;
        const { forwards } = shell;
        if (!forwards || !id) return [];
        const stop = forwards.isRunning(host.id, id) || forwards.isStarting(host.id, id);
        const verb = stop ? "Stop" : "Start";
        return [
          {
            id: `forward.toggle.${JSON.stringify([host.id, id])}`,
            group: "Host tools",
            label: `${verb} forward: ${rule.label}`,
            target: host.label,
            keywords: ["forward", "tunnel", rule.label],
            run: () => shell.hostActions.toggleForward(host.id, id),
          },
        ];
      }),
    ),
  ];
}
