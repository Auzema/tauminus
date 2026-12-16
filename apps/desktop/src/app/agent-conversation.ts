// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import { visibleText } from "@/features/terminal/visible-text.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { paneIds, type PaneId } from "@/features/workspace/layout.ts";
import { plainSshSpec } from "@/features/workspace/session-place.ts";
import { HOME_PROJECT } from "@/features/workspace/workspace.ts";
import { cliName } from "@/features/agents/agents-list.ts";
import { paneAgent } from "@/features/agents/pane-agent.ts";
import type { AgentStartView } from "@/ipc/agents.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import type { ConversationSpec } from "@/ipc/workspaces.ts";
import type { SessionSpec } from "@/ipc/sessions.ts";

/** The persisted reference is data. Only a user's resume action turns it into argv. */
function resumeArguments({ cli, id, hostId }: ConversationSpec): string[] {
  if (
    !id ||
    id.startsWith("-") ||
    /[\p{Cc}\p{Cs}]/u.test(id) ||
    new TextEncoder().encode(id).length > 256
  )
    throw new Error("The saved conversation ID is invalid.");
  if (cli === "codex") return ["resume", id];
  if (cli === "opencode" && hostId === null) {
    if (!/^ses_[a-zA-Z0-9]{1,64}$/u.test(id))
      throw new Error("The saved OpenCode session ID is invalid.");
    return ["--session", id];
  }
  if (cli !== "claude-code")
    throw new Error("This agent does not support resuming a conversation.");
  if (!/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/u.test(id))
    throw new Error("The saved Claude Code conversation ID is not a UUID.");
  return ["--resume", id];
}

/** Whether Resume conversation can start `ref` again: agent sleep stops only such an agent. */
export function canResume(ref: ConversationSpec): boolean {
  try {
    resumeArguments(ref);
    return true;
  } catch {
    return false;
  }
}

/** Copied pane specs share a single launch request. Reopening cannot start a second agent. */
export function plainAgentSpec(
  request: AgentStartView,
  label: string,
  hostLabel: string,
  conversation?: ConversationSpec,
): Extract<SessionSpec, { kind: "plain-agent" }> {
  let pending: AgentStartView | undefined = request;
  return {
    kind: "plain-agent",
    hostId: request.hostId,
    label,
    hostLabel,
    project: request.projectId ?? HOME_PROJECT,
    ...(request.folder ? { folder: request.folder } : {}),
    ...(request.taskCheckout ? { taskCheckout: request.taskCheckout } : {}),
    hasRequest: () => pending !== undefined,
    ...(conversation ? { conversation } : {}),
    takeRequest() {
      const first = pending;
      pending = undefined;
      return first;
    },
  };
}

/** Keep identity beside the pane before a native removal drops the list row. */
export function rememberPaneConversation(
  shell: Workbench,
  pane: PaneId,
  terminal: TerminalController,
): void {
  // A failed reattachment can share its key with a replacement. Only a live
  // attachment may supply new metadata for an existing saved runtime.
  if (terminal.getStatus().kind !== "running" || shell.chat.snapshot(pane)?.view === "chat") return;
  const row = paneAgent(shell, pane);
  if (
    row &&
    (row.source === "hook" || row.source === "screen" || row.source === "osc7501") &&
    (row.activity === "working" || row.activity === "needsInput" || row.activity === "idle")
  ) {
    terminal.agentReady = true;
  }
  if (row?.cli && row.conversation) {
    const conversation = { cli: row.cli, id: row.conversation, hostId: row.key.hostId };
    if (terminal.spec.kind === "runtime")
      shell.runtimeTabs.rememberConversation(pane, row.key, conversation);
    else terminal.rememberConversation(conversation);
  }
}

/** Read the CLI's last diagnostic after xterm has joined split chunks and interpreted styling. */
function rejectedReference(
  terminal: TerminalController,
  ref: ConversationSpec,
): string | undefined {
  const screen = terminal.terminal.buffer.active;
  const lines: string[] = [];
  for (
    let i = Math.max(0, screen.baseY + screen.cursorY - 32);
    i <= screen.baseY + screen.cursorY;
    i++
  ) {
    const line = screen.getLine(i);
    if (!line) continue;
    const value = line.translateToString(true);
    if (line.isWrapped && lines.length) lines[lines.length - 1] += value;
    else lines.push(value);
  }
  const prefix =
    ref.cli === "codex"
      ? /^no saved session found with id\s*:?\s*/iu
      : /^no conversation found with (?:session )?id\s*:?\s*/iu;
  for (const line of lines.toReversed()) {
    const diagnostic = line.trim().replace(/^error:\s*/iu, "");
    if (!prefix.test(diagnostic)) continue;
    const idAndHelp = diagnostic.replace(prefix, "");
    if (idAndHelp === ref.id || idAndHelp.startsWith(ref.id + ".")) return diagnostic;
  }
  return undefined;
}

/** A pending discard belongs to the exact pane, conversation and draft shown when requested. */
export function resumeLostPane(shell: Workbench, pane: PaneId): void | (() => void) {
  const original = shell.workspace.terminal(pane);
  const ref = original?.lostConversation;
  if (!original || !ref) return;
  const chat = shell.chat.snapshot(pane);
  if (chat?.draft) {
    return () => {
      if (
        shell.workspace.terminal(pane) === original &&
        original.lostConversation === ref &&
        shell.chat.snapshot(pane) === chat
      )
        replaceLostPane(shell, pane, ref);
    };
  }
  replaceLostPane(shell, pane, ref);
}

/** Replace only the lost pane. Split siblings, tab placement and focus survive the resume. */
function replaceLostPane(shell: Workbench, pane: PaneId, ref: ConversationSpec): void {
  const tab = shell.workspace.getSnapshot().tabs.find((item) => paneIds(item.root).includes(pane));
  if (!tab) return;
  const host = shell.hosts.getSnapshot().view.hosts.find((item) => item.id === ref.hostId);
  const saved = host && plainSshSpec(host);
  if (ref.hostId !== null && !saved) {
    shell.toast("The saved SSH host for this conversation is unavailable.");
    return;
  }
  const project = shell.projects
    .getSnapshot()
    .projects.find((item) => item.host === ref.hostId && item.id === tab.project);
  if (tab.project !== HOME_PROJECT && !project) {
    shell.toast("The project for this conversation is unavailable.");
    return;
  }
  const folder = tab.folder ?? project?.path;
  const place = { ...(project ? { project: project.id } : {}), ...(folder ? { folder } : {}) };
  const shellSpec: SessionSpec = saved
    ? { ...saved, ...place }
    : { kind: "local", project: project?.id ?? HOME_PROJECT, ...place };
  const fallback = (current: PaneId, reason: string) => {
    const fresh = shell.workspace.replacePane(current, shellSpec);
    if (fresh === undefined) return;
    // Print to the emulator only. Diagnostics never enter the shell's input stream.
    shell.workspace
      .terminal(fresh)
      ?.terminal.writeln("Resume conversation failed: " + visibleText(reason));
  };
  let args: string[];
  try {
    args = resumeArguments(ref);
  } catch (error) {
    fallback(pane, messageOf(error));
    return;
  }
  const request: AgentStartView = {
    hostId: ref.hostId,
    cli: ref.cli,
    args,
    projectId: project?.id ?? null,
    folder: folder ?? null,
    executable: null,
  };
  const resumed = shell.workspace.replacePane(
    pane,
    plainAgentSpec(request, cliName(ref.cli), host?.label ?? "This computer", ref),
  );
  const terminal = resumed === undefined ? undefined : shell.workspace.terminal(resumed);
  if (!terminal || resumed === undefined) return;
  const check = () => {
    const state = terminal.getStatus();
    // An opened PTY can still be about to reject the reference. Once the
    // agent presents an evidenced prompt or turn,
    // its eventual exit belongs to that conversation. Keep the transcript.
    if (terminal.agentReady) {
      stop();
      return;
    }
    if (state.kind !== "exited" && state.kind !== "failed" && state.kind !== "cached") return;
    // Loss of a connection says nothing about whether the resumed process failed.
    if (
      state.kind === "cached" ||
      (state.kind === "failed" && state.agentLost) ||
      (state.kind === "exited" && (state.lost || state.code === 0 || state.code === null))
    ) {
      stop();
      return;
    }
    if (state.kind === "exited" && !terminal.outputSettled) return;
    stop();
    // Planning stopped before Codex could inspect the saved thread. Keep its pane intact.
    if (
      state.kind === "failed" &&
      state.code === "unsupported_codex_approval" &&
      ref.cli === "codex" &&
      ref.hostId === null
    )
      return;
    const rejection = state.kind === "exited" ? rejectedReference(terminal, ref) : undefined;
    if (state.kind === "exited" && terminal.agentResponded && !rejection) return;
    const cause =
      state.kind === "failed"
        ? state.message
        : (rejection ?? cliName(ref.cli) + " exited with code " + String(state.code));
    queueMicrotask(() => {
      const chat = shell.chat.snapshot(resumed);
      if (shell.workspace.terminal(resumed) === terminal && !chat?.draft && chat?.view !== "chat")
        fallback(resumed, cause);
    });
  };
  const stop = terminal.subscribe(check);
  check();
}
