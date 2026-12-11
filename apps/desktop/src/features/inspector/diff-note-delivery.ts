// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { TaskCheckoutSelection } from "@/ipc/projects.ts";
import { TaskLineDrafts } from "../hosts/task-line-drafts.ts";
import type { Workbench } from "@/app/workbench.ts";
import type { WorkbenchOptions } from "@/app/window-state.ts";
import { statusWord, type ListedAgent } from "@/features/agents/agents-list.ts";
import { isRelocatedAgentPane, paneAgent } from "@/features/agents/pane-agent.ts";
import { AUTHENTICATION_PROMPT, type UserSendOutcome } from "@/features/terminal/auto-input.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { asPaste, defusePaste } from "@/features/terminal/paste.ts";
import { agentKeyId } from "@/ipc/agents.ts";
import { paneIds, type PaneId } from "@/features/workspace/layout.ts";
import { HOME_PROJECT, type Tab } from "@/features/workspace/workspace.ts";
import {
  type AgentInputConfirmationView,
  type AgentInputGuardView,
  type AgentsClient,
  type DiffNotesClient,
  type DiffNoteVersionSpec,
} from "@/ipc/index.ts";

/** An open agent session in a specific project that may receive diff line notes. */
export interface ProjectAgentTarget {
  readonly paneId: PaneId;
  readonly tabId: string;
  readonly agentKey?: string;
  readonly sessionId: number | undefined;
  readonly title: string;
  readonly hostLabel: string;
  readonly projectName: string;
  readonly statusLabel: string;
}

export class DiffNoteDelivery {
  readonly taskDrafts = new TaskLineDrafts();
  readonly client: DiffNotesClient | undefined;
  readonly #app: Workbench;
  readonly #gate: AgentsClient["gateUserSend"];

  constructor(app: Workbench, options: WorkbenchOptions) {
    this.#app = app;
    this.client = options.diffNotes;
    this.#gate =
      options.gateUserSend ??
      (async (id, offerConfirmation) => (await app.agents()).gateUserSend(id, offerConfirmation));
  }

  /**
   * Lists open agent sessions belonging strictly to `projectId` (verifying each
   * pane individually, plus non-Home project existence and matching host/path).
   * Plain terminals, non-agent split panes, and agents in other projects are
   * never offered.
   */
  targets(
    projectId: string,
    snapshot = this.#app.agentSessions?.getSnapshot(),
    checkout?: TaskCheckoutSelection,
  ): ProjectAgentTarget[] {
    const targetProject = this.resolveTargetProject(projectId);
    if (!targetProject) return [];
    const hosts = this.#app.hosts.getSnapshot().view.hosts;
    const names = this.#app.tabNames.getSnapshot();
    const hostLabel =
      targetProject.host === null
        ? "This computer"
        : (hosts.find((h) => h.id === targetProject.host)?.label ?? "Saved host");
    const out: ProjectAgentTarget[] = [];
    for (const tab of this.#app.workspace.getSnapshot().tabs) {
      if (tab.kind === "diff" || tab.kind === "preview") continue;
      const panes = paneIds(tab.root);
      const baseTitle = names.get(tab.id) ?? tab.name;
      for (const paneId of panes) {
        const controller = this.#app.workspace.terminal(paneId);
        const row = paneAgent(this.#app, paneId, "target", snapshot?.rows);
        if (
          !controller ||
          !this.#isProjectAgentPane(
            tab,
            paneId,
            controller,
            projectId,
            targetProject,
            row,
            snapshot?.loaded === true,
            checkout,
          )
        ) {
          continue;
        }
        const paneTitle = controller.title || controller.defaultTitle;
        const title =
          panes.length > 1
            ? tab.name
              ? `${baseTitle ?? tab.name} (${paneTitle})`
              : baseTitle && baseTitle !== paneTitle
                ? `${baseTitle} (${paneTitle})`
                : paneTitle
            : (baseTitle ?? paneTitle);
        out.push({
          paneId,
          tabId: tab.id,
          ...(row ? { agentKey: agentKeyId(row.key) } : {}),
          sessionId: controller.sessionId,
          title,
          hostLabel,
          projectName: targetProject.name,
          statusLabel: this.#agentStatusLabel(controller, row),
        });
      }
    }
    return out;
  }

  /**
   * Sends formatted diff line notes into `targetPaneId` as one bracketed paste
   * without appending Enter (`\r` or `\n`), routed through the user-send gate
   * and the target host's command guard. Requires verified bracketed paste mode
   * both at admission and immediately before writing bytes. Consumes only the
   * exact `(id, revision)` note versions when full delivery succeeds, and treats
   * post-delivery cleanup errors as non-retryable.
   */
  async send(
    projectId: string,
    targetPaneId: string,
    payload: string,
    sentNotes: readonly DiffNoteVersionSpec[],
    confirmed?: AgentInputConfirmationView,
    offerConfirmation = false,
    context?: {
      sourceProblem: () => string | undefined;
      verifySource: () => Promise<string | undefined>;
      checkout: TaskCheckoutSelection;
      target: ProjectAgentTarget;
    },
  ): Promise<UserSendOutcome> {
    if (payload.length === 0) {
      return { ok: false, reason: "No notes to send" };
    }
    // Never append or transmit a trailing newline or carriage return on a diff-note send.
    const cleanPayload = payload.replace(/[\r\n]+$/u, "");
    if (cleanPayload.length === 0) {
      return { ok: false, reason: "No notes to send" };
    }
    const verifyTarget = (): string | undefined => {
      const problem = context?.sourceProblem();
      if (problem) return problem;
      const targetProject = this.resolveTargetProject(projectId);
      if (!targetProject) {
        return "Target session is not an agent in this project";
      }
      const snapshot = this.#app.agentSessions?.getSnapshot();
      const owner = this.#app.workspace
        .getSnapshot()
        .tabs.find((tab) => paneIds(tab.root).includes(targetPaneId));
      const paneController = this.#app.workspace.terminal(targetPaneId);
      const row = paneAgent(this.#app, targetPaneId, "target", snapshot?.rows);
      if (
        context &&
        (paneController?.sessionId !== context.target.sessionId ||
          (row ? agentKeyId(row.key) : undefined) !== context.target.agentKey)
      )
        return "The selected agent session changed.";
      if (
        !owner ||
        !paneController ||
        !this.#isProjectAgentPane(
          owner,
          targetPaneId,
          paneController,
          projectId,
          targetProject,
          row,
          snapshot?.loaded === true,
          context?.checkout,
        )
      ) {
        return "Target session is not an agent in this project";
      }
      if (!this.#app.terminalInput.takesKeys(paneController)) {
        return "Session unavailable";
      }
      if (this.#app.terminalInput.secretLatched(targetPaneId)) {
        return AUTHENTICATION_PROMPT;
      }
      return paneController.agentPasteProblem(sentNotes.length > 0);
    };
    const controller = this.#app.workspace.terminal(targetPaneId);
    const session = controller?.sessionId;
    if (!controller || session === undefined) {
      return { ok: false, reason: verifyTarget() ?? "Session unavailable" };
    }
    const guards: AgentInputGuardView[] = [{ session, epoch: controller.inputEpoch, seen: null }];
    const outcome = await this.#app.terminalInput.automaticInput.sendUser(
      controller,
      (sessionId) =>
        confirmed
          ? this.#app.agents().then((agents) => agents.gateInput(sessionId, confirmed))
          : this.#gate(sessionId, offerConfirmation),
      () => {
        const pasted = defusePaste(asPaste(cleanPayload, true));
        controller.type(pasted, { paste: true, pasteConfirmed: true });
      },
      () => (controller.sessionId === session ? verifyTarget() : "Session unavailable"),
      guards,
      confirmed,
      offerConfirmation,
      context?.verifySource,
    );
    if (outcome.ok && this.client && sentNotes.length > 0) {
      try {
        await this.client.consume(projectId, sentNotes);
      } catch (failure) {
        const detail = failure instanceof Error ? failure.message : "Could not clear sent notes.";
        return {
          ok: true,
          cleanupError: `Notes were sent, but sent notes could not be cleared: ${detail}`,
        };
      }
    }
    return outcome;
  }

  resolveTargetProject(
    projectId: string,
  ):
    | { readonly host: string | null; readonly path: string | undefined; readonly name: string }
    | undefined {
    const projectView = this.#app.projects.getSnapshot().projects.find((p) => p.id === projectId);
    if (projectId === HOME_PROJECT) {
      if (projectView && (projectView.host !== null || projectView.path.trim().length === 0)) {
        return undefined;
      }
      return {
        host: null,
        path: projectView?.path,
        name: projectView?.name ?? "Home",
      };
    }
    if (!projectView || !projectView.hostKnown || projectView.path.trim().length === 0) {
      return undefined;
    }
    return {
      host: projectView.host,
      path: projectView.path,
      name: projectView.name,
    };
  }

  #isProjectAgentPane(
    tab: Tab,
    paneId: PaneId,
    controller: TerminalController,
    projectId: string,
    targetProject: { readonly host: string | null; readonly path: string | undefined },
    row: ListedAgent | undefined,
    loaded: boolean,
    checkout?: TaskCheckoutSelection,
  ): boolean {
    if (tab.kind === "diff" || tab.kind === "preview") return false;
    if (checkout) {
      const spec = controller.spec;
      const admitted =
        spec.kind === "plain-agent" && spec.key
          ? spec.taskCheckout
          : spec.kind === "runtime" &&
              row &&
              !row.stale &&
              row.pane != null &&
              row.pane === controller.tmuxPane
            ? this.#app.runtimeTabs.taskCheckoutFor(paneId, row.key)
            : undefined;
      if (
        !admitted ||
        admitted.projectId !== projectId ||
        admitted.projectPath !== targetProject.path ||
        admitted.identity !== checkout.identity ||
        admitted.branch !== checkout.branch ||
        admitted.path !== checkout.path ||
        controller.sessionId === undefined ||
        controller.getStatus().kind !== "running"
      )
        return false;
    }
    // The tab describes the new placement, while the verified tmux pane still owns its agent.
    if (isRelocatedAgentPane(controller, row, tab.project)) {
      return row.key.hostId === targetProject.host && (row.projectId ?? HOME_PROJECT) === projectId;
    }
    if (
      tab.folder !== undefined &&
      targetProject.path !== undefined &&
      tab.folder !== targetProject.path &&
      tab.folder !== checkout?.path
    ) {
      return false;
    }
    const spec = controller.spec;
    if (spec.kind === "plain-agent") {
      if (spec.hostId !== targetProject.host) return false;
      const specProject =
        spec.project ?? (tab.kind === "agent" ? this.#app.tabs.tabPlace(tab).project : null);
      if (specProject !== projectId) return false;
      if (
        spec.folder !== undefined &&
        targetProject.path !== undefined &&
        spec.folder !== targetProject.path &&
        spec.folder !== checkout?.path
      ) {
        return false;
      }
      const startingOwnLaunch =
        controller.getStatus().kind === "starting" &&
        (controller.hasPlainAgentRequest || spec.hasRequest?.() !== false);
      if (spec.key === undefined && !startingOwnLaunch) return false;
      if (spec.key !== undefined) {
        if (spec.key.hostId !== targetProject.host) return false;
        if (
          row &&
          (row.key.hostId !== targetProject.host || (row.projectId ?? HOME_PROJECT) !== projectId)
        ) {
          return false;
        }
      }
      return true;
    }
    if (spec.kind === "runtime") {
      if (spec.hostId !== targetProject.host) return false;
      if (spec.project !== undefined && spec.project !== projectId) return false;
      // An extra tmux window belongs to the agent only when the row identifies its live pane.
      if (
        this.#app.runtimeTabs.isSecondaryControlPane(paneId) &&
        (row?.pane == null || row.pane !== controller.tmuxPane)
      )
        return false;
      if (row) {
        return (
          row.key.hostId === targetProject.host && (row.projectId ?? HOME_PROJECT) === projectId
        );
      }
      if (loaded) return false;
      return tab.kind === "agent" && tab.host === targetProject.host && tab.project === projectId;
    }
    return false;
  }

  #agentStatusLabel(controller: TerminalController, row: ListedAgent | undefined): string {
    if (row) {
      const base = statusWord(row);
      return row.stale ? `${base} (cached)` : base;
    }
    const status = controller.getStatus().kind;
    return status === "starting" ? "Starting" : "Unknown";
  }
}
