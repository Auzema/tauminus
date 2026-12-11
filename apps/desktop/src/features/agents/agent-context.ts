// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { TaskCheckoutSelection } from "@/ipc/projects.ts";
import type { Workbench } from "@/app/workbench.ts";
import type { AgentInputConfirmationView } from "@/ipc/index.ts";
import type { UserSendOutcome } from "@/features/terminal/auto-input.ts";
import type { ProjectAgentTarget } from "@/features/inspector/diff-note-delivery.ts";

export class AgentContext {
  readonly #app: Workbench;

  constructor(app: Workbench) {
    this.#app = app;
  }

  showAgentContext(project: string, title: string, payload: string): void {
    const targets = this.#app.diffNotes.targets(project);
    this.#app.setState({
      ...this.#app.getState(),
      agentContext: { project, title, payload, targets },
    });
  }

  showAgentPath(project: string, path: string): void {
    if (/\p{Cc}/u.test(path)) {
      this.#app.toast("The path contains control characters and cannot be pasted into the agent.");
      return;
    }
    this.showAgentContext(project, "Send path to agent", path);
  }

  closeAgentContext(): void {
    this.#app.setState({ ...this.#app.getState(), agentContext: undefined });
  }

  showAgentUpload(project: string, target: ProjectAgentTarget): void {
    const place = this.#app.diffNotes.resolveTargetProject(project);
    if (!place?.path || target.sessionId === undefined) {
      this.#app.toast("Open an agent in a saved project first.");
      return;
    }
    this.#app.setState({
      ...this.#app.getState(),
      agentContext: {
        project,
        title: "Upload file for agent",
        payload: "",
        targets: [target],
        upload: { host: place.host, root: place.path },
      },
    });
  }

  async sendAgentContext(
    project: string,
    target: ProjectAgentTarget,
    payload: string,
    confirmed?: AgentInputConfirmationView,
    source?: {
      checkout: TaskCheckoutSelection;
      sourceProblem: () => string | undefined;
      verifySource: () => Promise<string | undefined>;
    },
  ): Promise<UserSendOutcome> {
    const current = () =>
      target.sessionId !== undefined &&
      this.#app.workspace.terminal(target.paneId)?.sessionId === target.sessionId;
    const changed = { ok: false, reason: "The selected agent session changed." } as const;
    if (!current()) return changed;
    const outcome = await this.#app.diffNotes.send(
      project,
      target.paneId,
      payload,
      [],
      confirmed,
      true,
      source ? { ...source, target } : undefined,
    );
    return !outcome.ok && !current() ? changed : outcome;
  }
}
