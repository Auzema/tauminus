// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { notifyGitRefresh } from "@/ipc/git-refresh.ts";
import { ringBell } from "@/features/terminal/bell.ts";
import { RestoreFolderError, TerminalController } from "@/features/terminal/controller.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import { HOME_PROJECT, Workspace } from "@/features/workspace/workspace.ts";
import { rememberPaneConversation, resumeLostPane } from "@/app/agent-conversation.ts";
import type { FullOutputSpec, GridSize, SessionSpec } from "@/ipc/index.ts";
import {
  groupKey,
  plainSshSpec,
  savedHostId,
  sessionHost,
} from "@/features/workspace/session-place.ts";
import type { Workbench } from "@/app/workbench.ts";
import type { WorkbenchOptions } from "@/app/window-state.ts";

function checkRestoredProblem(problem: { kind: string; message: string } | null | undefined): void {
  if (!problem) return;
  if (["missing", "notADirectory", "unreadable"].includes(problem.kind))
    throw new RestoreFolderError(problem.message);
  throw new Error(problem.message);
}

export function createWorkspace(
  app: Workbench,
  options: WorkbenchOptions,
): Workspace<TerminalController, SessionSpec> {
  return new Workspace<TerminalController, SessionSpec>(
    (paneId, spec, session) => {
      const links = options.links;
      const saved =
        spec?.kind === "host" || spec?.kind === "unavailable" ? sessionHost(spec) : undefined;
      // Set once the controller exists: triggers fire only after output.
      let created: TerminalController | undefined;
      const restoredProject =
        (spec?.kind === "host" || spec?.kind === "local") &&
        (app.savedWorkspaces.openingSaved || spec.folder !== undefined)
          ? spec.project
          : undefined;
      const chooseProjectFolder =
        restoredProject && restoredProject !== HOME_PROJECT && options.projects
          ? () => {
              const project = app.projects
                .getSnapshot()
                .projects.find((p) => p.id === restoredProject);
              if (project)
                app.setState({ ...app.getState(), restorePath: { project, pane: paneId } });
              else app.hosts.notify("The saved project is unavailable.");
            }
          : undefined;
      const controller = new TerminalController(options.sessions, {
        resumeConversation: () => resumeLostPane(app, paneId),
        restoredLocal: app.savedWorkspaces.openingSaved && spec?.kind === "local",
        ...(session !== undefined ? { adopt: session } : {}),
        ...(chooseProjectFolder ? { chooseFolder: chooseProjectFolder } : {}),
        ...((spec?.kind === "host" && (spec.folder !== undefined || spec.restoreProjectFolder)) ||
        (spec?.kind === "local" && spec.folder !== undefined && !chooseProjectFolder)
          ? {
              changeSavedFolder: (folder: string) =>
                app.savedWorkspaces.repairFolder(paneId, folder),
            }
          : {}),
        ...(spec?.kind === "local" &&
        spec.folder === undefined &&
        restoredProject &&
        restoredProject !== HOME_PROJECT &&
        options.projects
          ? {
              checkRestoreFolder: async () => {
                const checked = await options.projects!.check(restoredProject);
                checkRestoredProblem(checked.problem);
              },
            }
          : {}),
        suggestions: app.terminalTools.suggestionsFor(paneId, spec),
        ...(options.listCompletionDirectory && {
          paths: {
            current: () => {
              const tab = app.workspace.activeTab;
              const launched = created?.spec;
              if (
                tab?.kind !== "terminal" ||
                tab.focused !== paneId ||
                (launched?.kind !== "local" && launched?.kind !== "host")
              )
                return undefined;
              const host = launched.kind === "local" ? null : launched.hostId;
              const target = launched.kind === "host" ? launched.target : undefined;
              if (host !== null) {
                const savedHost = app.hosts
                  .getSnapshot()
                  .view.hosts.find((item) => item.id === host);
                if (
                  !target ||
                  savedHost?.protocol !== "ssh" ||
                  JSON.stringify(savedHost.target) !== JSON.stringify(target)
                )
                  return undefined;
              }
              const id = launched.project ?? (tab.host === host ? tab.project : undefined);
              const project = app.projects
                .getSnapshot()
                .projects.find((p) => p.id === id && p.host === host && p.hostKnown);
              return project
                ? {
                    project: project.id,
                    root: project.path,
                    host: target?.destination.host ?? null,
                  }
                : undefined;
            },
            list: options.listCompletionDirectory,
          },
        }),
        ...(spec?.kind === "local" &&
          spec.project && {
            taskPortChecker: (folder: string) => app.projects.taskPortChecker(spec.project, folder),
          }),
        onCommandEnded: () => {
          const owner = app.workspace
            .getSnapshot()
            .tabs.find((tab) => paneIds(tab.root).includes(paneId));
          if (owner) notifyGitRefresh(owner.project, "commandEnded");
        },
        ...(app.hostLinks ? { hostLinks: app.hostLinks } : {}),
        ...(app.observedAgents ? { observer: app.observedAgents } : {}),
        ...(saved && {
          openFresh: () => {
            const host = app.hosts
              .getSnapshot()
              .view.hosts.find((current) => current.id === saved.id);
            const fresh = host && plainSshSpec(host);
            if (fresh) {
              const tab = app.workspace
                .getSnapshot()
                .tabs.find((candidate) => paneIds(candidate.root).includes(paneId));
              if (tab?.host === saved.id && tab.project !== null) {
                const placement = {
                  host: saved.id,
                  project: tab.project,
                  kind: "terminal",
                } as const;
                app.tabs.opened(
                  app.workspace.newTab(placement, { ...fresh, project: tab.project }),
                );
              } else {
                app.tabs.connect(fresh);
              }
            } else {
              app.hosts.notify(`${saved.label}: a new SSH terminal is unavailable`);
            }
          },
        }),
        ...(options.renderer ? { renderer: options.renderer } : {}),
        ...(options.findRunner ? { findRunner: options.findRunner } : {}),
        // The Terminal settings for this pane's host, and what they act through.
        config: app.settings.terminalFeed(savedHostId(spec) ?? null),
        copy: (text: string) => app.terminalTools.copyText(text),
        writeBlockText: (text) => app.terminalTools.writeBlockClipboardText(text),
        ring: ringBell,
        ...(options.clipboardGate
          ? {
              clipboardGate: options.clipboardGate,
              onClipboardHostAllowed: (hostId, settings) => app.settings.take(settings, hostId),
            }
          : {}),
        ...(spec ? { spec } : {}),
        ...(savedHostId(spec) ? { prod: app.hosts.prodMarkFor(savedHostId(spec) ?? "") } : {}),
        ...(app.terminalTools.historyClient
          ? { beginRecord: () => app.terminalTools.recorderFor(paneId, spec) }
          : {}),
        ...(app.terminalTools.outputsClient
          ? {
              watchOutputs: (id: string, size: GridSize) =>
                app.terminalTools.watchOutputs(id, size),
              openOutput: (output: FullOutputSpec, title: string) =>
                app.terminalTools.openOutput(output, title),
            }
          : {}),
        ...(app.triggers
          ? {
              highlights: app.terminalTools.highlightsFor(spec),
              triggers: {
                source: app.terminalTools.highlightsFor(spec),
                fired: (batch) => {
                  if (created) app.terminalTools.onTriggers(paneId, created, spec, batch);
                },
              },
            }
          : {}),
        mac: app.platform === "mac",
        ...(app.zmodem ? { zmodem: app.zmodem } : {}),
        specChanged: () => app.savedWorkspaces.paneSpecChanged?.(),
        leftRunning: () =>
          app.hosts.notify(
            "The terminal in the closed tab could not be reached, so its process may still run. It gets a tab again when the window reloads",
          ),
        ...(links
          ? {
              openLink: (url: string) => {
                links
                  .open(url)
                  .catch((error: unknown) => console.warn("could not open link", error));
              },
            }
          : {}),
      });
      created = controller;
      controller.setKeyHandler((event) => app.handleKey(event));
      app.terminalInput.bindPane(paneId, controller);
      // A secret typed into a session that went away ends with it: the next
      // session starts at its own prompt.
      controller.subscribe(() => {
        rememberPaneConversation(app, paneId, controller);
        if (controller.getStatus().kind !== "running") app.terminalInput.forget(paneId);
        app.tabs.surface(paneId);
      });
      // Not over Telnet: it reports running once TCP connects, and the text
      // would go to the device's login prompt.
      // Restoring the layout must not replay a startup snippet that launches an agent.
      if (!app.savedWorkspaces.openingSaved && (spec?.kind === "host" || spec?.kind === "mosh"))
        app.terminalInput.startupOn(controller, spec.hostId);
      controller.adopt();
      return controller;
    },
    // A strip shows the tabs the host tree lists together (rule T1).
    (tab) => groupKey(app.tabs.tabPlace(tab)),
  );
}
