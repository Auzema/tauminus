// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import type { UserSendOutcome } from "@/features/terminal/auto-input.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { paneIds, type PaneId } from "@/features/workspace/layout.ts";
import { agentKeyId, type AgentKeyView } from "@/ipc/agents.ts";
import type { AgentChatClient, AgentChatEvent, ChatReceiver } from "@/ipc/agent-chat.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";
import type { ChatEvent } from "./chat/AgentChat.tsx";

interface PaneChatState {
  readonly identity: string;
  readonly view: "cli" | "chat";
  readonly pending: boolean;
  readonly status: "ready" | "failed";
  readonly error?: string | undefined;
  readonly draft: string;
  /** An unsent draft from another branch requires an explicit decision before reuse. */
  readonly draftOrigin?: string | undefined;
  readonly events: readonly ChatEvent[];
}

type ChatTerminal = Pick<
  TerminalController,
  "spec" | "setChatInputLocked" | "resumeFromChat" | "rememberConversation"
>;

interface PaneContext {
  controller: ChatTerminal;
  project: string;
  folder: string | undefined;
}

export function chatPaneContext(shell: Workbench, pane: PaneId): PaneContext | undefined {
  const retained = shell.workspace.getRetainedTerminals().find((entry) => entry.paneId === pane);
  const controller = shell.workspace.terminal(pane) ?? retained?.terminal;
  const spec = controller?.spec;
  if (!controller || spec?.kind !== "plain-agent") return undefined;
  const tab =
    retained?.tab ??
    shell.workspace
      .getSharedSnapshot()
      .tabs.find((candidate) => paneIds(candidate.root).includes(pane));
  if (!tab) return undefined;
  const project = spec.project ?? tab.project;
  const target = shell.diffNotes.resolveTargetProject(project);
  if (
    !target ||
    target.host !== spec.hostId ||
    (spec.folder && target.path && spec.folder !== target.path)
  )
    return undefined;
  return { controller, project, folder: target.path };
}

interface Conversation {
  controller: ChatTerminal;
  project: string;
  folder: string | undefined;
  conversation: string | undefined;
  key: AgentKeyView;
  state: PaneChatState;
  receiver?: ChatReceiver;
  token: string;
  revision: number;
  sending: boolean;
  resuming: boolean;
}

const unavailable = (reason: string) => ({ available: false, reason, retryable: false });
const changed = "The selected agent session changed.";
const detail = (err: unknown) =>
  err instanceof Error ? err.message : "The agent did not respond.";
const historyLimit = 200;
const eventTextLimit = 64 * 1024;
const historyTextLimit = 256 * 1024;

/** One conversation per pane, including while its tab is unmounted. */
export class AgentChatStore {
  readonly #panes = new Map<PaneId, Conversation>();
  readonly #listeners = new Set<() => void>();
  #sequence = 0;

  readonly #lookup: (pane: PaneId) => PaneContext | undefined;
  readonly #report: (message: string) => void;
  readonly #client: AgentChatClient | undefined;

  constructor(
    lookup: (pane: PaneId) => PaneContext | undefined,
    report: (message: string) => void,
    client?: AgentChatClient,
  ) {
    this.#lookup = lookup;
    this.#report = report;
    this.#client = client;
  }

  subscribe = (listener: () => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  snapshot = (pane: PaneId) => this.#panes.get(pane)?.state;

  async availability(controller: Pick<ChatTerminal, "spec">) {
    const spec = controller.spec;
    if (spec.kind !== "plain-agent")
      return unavailable("This runtime cannot confirm that the previous agent process stopped.");
    if (spec.hostId !== null)
      return unavailable("Remote agent handoff is unavailable on this host.");
    if (!spec.key) return unavailable("This agent has no running CLI to switch.");
    if (!this.#client) return unavailable("The native chat adapter is unavailable.");
    try {
      return await this.#client.state(spec.key);
    } catch (error) {
      return unavailable(detail(error));
    }
  }

  #matches(pane: PaneId, entry: Conversation) {
    const context = this.#lookup(pane);
    const spec = context?.controller.spec;
    return (
      context?.controller === entry.controller &&
      context.project === entry.project &&
      context.folder === entry.folder &&
      spec?.kind === "plain-agent" &&
      !!spec.key &&
      (entry.resuming || agentKeyId(spec.key) === agentKeyId(entry.key)) &&
      (!entry.receiver || spec.conversation?.id === entry.conversation)
    );
  }

  #live(pane: PaneId, entry: Conversation) {
    return this.#panes.get(pane) === entry && this.#matches(pane, entry);
  }

  #update(entry: Conversation, change: Partial<PaneChatState>) {
    entry.state = { ...entry.state, ...change };
    for (const listener of this.#listeners) listener();
  }

  #event(entry: Conversation, kind: ChatEvent["kind"], text: string, id = ++this.#sequence) {
    const event = { id, kind, text: text.slice(0, eventTextLimit) };
    // The receiving process may answer before the send acknowledgement reaches the webview.
    const events = [...entry.state.events];
    const following = events.findIndex((existing) => Number(existing.id) > id);
    events.splice(following === -1 ? events.length : following, 0, event);
    let retained = 0;
    let start = events.length;
    while (start > 0 && events.length - start < historyLimit) {
      retained += events[start - 1]!.text.length;
      if (retained > historyTextLimit) break;
      start--;
    }
    this.#update(entry, { events: events.slice(start) });
  }

  async open(pane: PaneId) {
    const context = this.#lookup(pane);
    const spec = context?.controller.spec;
    if (
      !context ||
      !this.#client ||
      spec?.kind !== "plain-agent" ||
      spec.hostId !== null ||
      !spec.key
    )
      return;
    const { controller, project, folder } = context;
    let entry = this.#panes.get(pane);
    if (entry && !this.#matches(pane, entry)) {
      this.#forget(pane, entry);
      entry = undefined;
    }
    if (entry?.state.pending || entry?.sending || entry?.state.view === "chat") return;
    if (!entry) {
      entry = {
        controller,
        project,
        folder,
        conversation: spec.conversation?.id,
        key: spec.key,
        token: String(++this.#sequence),
        sending: false,
        resuming: false,
        revision: 0,
        state: {
          identity: JSON.stringify([project, spec.conversation?.id]),
          view: "cli",
          pending: false,
          status: "ready",
          draft: "",
          events: [],
        },
      };
      this.#panes.set(pane, entry);
    }
    if (!this.#live(pane, entry)) return;
    const current = entry;
    const key = spec.key;
    current.key = key;
    current.token = String(++this.#sequence);
    this.#update(current, { view: "chat", pending: true, status: "ready", error: undefined });
    // The channel can deliver output before the command returns its generation.
    let early: AgentChatEvent[] = [];
    let earlySize = 0;
    let accepted: ChatReceiver | undefined;
    const receive = (event: AgentChatEvent) => {
      if (!this.#live(pane, current)) return;
      if (!accepted) {
        const text = event.text.slice(0, eventTextLimit);
        earlySize += text.length;
        while (early.length && (early.length >= historyLimit || earlySize > historyTextLimit)) {
          earlySize -= early.shift()!.text.length;
        }
        early.push({ ...event, text });
        return;
      }
      if (current.receiver !== accepted || accepted.generation !== event.generation) return;
      if (event.kind === "restored") {
        this.#update(current, { status: "ready", error: undefined });
      } else if (event.kind === "closed" || event.kind === "error") {
        this.#update(current, {
          status: "failed",
          error: event.text || current.state.error || "The structured process stopped.",
        });
      } else this.#event(current, event.kind === "turnError" ? "error" : "assistant", event.text);
    };
    try {
      await controller.setChatInputLocked(true);
      if (!this.#live(pane, current)) return;
      const reply = await this.#client.open(key, receive);
      accepted = { key, generation: reply.generation };
      if (!this.#live(pane, current)) {
        await this.#client.close(accepted);
        return;
      }
      current.receiver = accepted;
      const previous = current.conversation;
      const draftOrigin = current.state.draftOrigin ?? previous ?? "unverified CLI session";
      current.conversation = reply.conversation;
      // An inspector preview made during handoff did not yet name this verified branch.
      if (previous !== reply.conversation) current.token = String(++this.#sequence);
      controller.rememberConversation({
        cli: reply.cli,
        hostId: spec.hostId,
        id: reply.conversation,
      });
      if (!this.#live(pane, current)) return;
      this.#update(current, {
        pending: false,
        identity: JSON.stringify([project, reply.conversation]),
        events:
          reply.history?.map((line) => ({
            id: ++this.#sequence,
            kind: line.user ? "user" : "assistant",
            text: line.text,
          })) ?? (previous === reply.conversation ? current.state.events : []),
        draftOrigin:
          current.state.draft && draftOrigin !== reply.conversation ? draftOrigin : undefined,
      });
      for (const event of early) receive(event);
      early = [];
    } catch (error) {
      if (!this.#live(pane, current)) return;
      await controller.setChatInputLocked(false);
      this.#update(current, {
        view: "cli",
        status: "failed",
        pending: false,
        error: detail(error),
      });
    }
  }

  async raw(pane: PaneId) {
    const entry = this.#panes.get(pane);
    if (!entry?.receiver || entry.state.pending || !this.#live(pane, entry)) return;
    const { spec: before } = entry.controller;
    if (entry.sending && before.kind === "plain-agent" && before.conversation?.cli === "opencode") {
      this.#report("Wait for the current OpenCode reply before returning to the CLI.");
      return;
    }
    this.#update(entry, { pending: true, error: undefined });
    try {
      entry.resuming = true;
      await entry.controller.resumeFromChat(entry.receiver);
      if (!this.#live(pane, entry)) return;
      const spec = entry.controller.spec;
      if (spec.kind === "plain-agent" && spec.key) entry.key = spec.key;
      entry.token = String(++this.#sequence);
      delete entry.receiver;
      await entry.controller.setChatInputLocked(false);
      this.#update(entry, { view: "cli", status: "ready", pending: false });
    } catch (error) {
      if (this.#live(pane, entry)) {
        // A refused handoff can leave the original receiver live. Its channel reports closure.
        const reason = detail(error);
        this.#update(entry, {
          pending: false,
          error: entry.state.status === "failed" ? reason : undefined,
        });
        if (entry.state.status === "ready") this.#report(reason);
      }
    } finally {
      entry.resuming = false;
    }
  }

  async retry(pane: PaneId) {
    const entry = this.#panes.get(pane);
    if (!entry || !this.#live(pane, entry)) return;
    if (entry.receiver) {
      await this.raw(pane);
      if (!this.#live(pane, entry) || entry.state.view !== "cli") return;
      const { spec } = entry.controller;
      if (spec.kind === "plain-agent" && spec.conversation?.cli === "claude-code") {
        this.#report("Send a message in the raw CLI. When Claude finishes its reply, choose Chat.");
        return;
      }
    }
    await this.open(pane);
  }

  draft(pane: PaneId, text: string) {
    const entry = this.#panes.get(pane);
    if (!entry || entry.state.draftOrigin || !this.#live(pane, entry)) return;
    entry.revision++;
    this.#update(entry, { draft: text });
  }

  resolvePreviousDraft(pane: PaneId, identity: string, keep: boolean) {
    const entry = this.#panes.get(pane);
    if (
      !entry ||
      entry.state.identity !== identity ||
      !entry.state.draftOrigin ||
      entry.state.pending ||
      entry.state.view !== "chat" ||
      !this.#live(pane, entry)
    )
      return;
    entry.revision++;
    this.#update(entry, { draftOrigin: undefined, draft: keep ? entry.state.draft : "" });
  }

  current(project: string, pane: PaneId) {
    const entry = this.#panes.get(pane);
    if (entry?.project !== project || !this.#live(pane, entry)) return undefined;
    const kind = entry.state.view;
    const spec = entry.controller.spec;
    const token =
      kind === "cli" && spec.kind === "plain-agent"
        ? JSON.stringify([entry.token, spec.conversation?.id])
        : entry.token;
    return { kind, token };
  }

  async send(project: string, pane: PaneId, token: string, text: string): Promise<UserSendOutcome> {
    const entry = this.#panes.get(pane);
    if (entry?.project !== project || entry.token !== token) return { ok: false, reason: changed };
    try {
      await this.#send(pane, entry, text);
      return { ok: true };
    } catch (error) {
      return error instanceof SessionCommandError && error.code === "unconfirmed"
        ? { ok: false, reason: detail(error), uncertain: true }
        : { ok: false, reason: detail(error) };
    }
  }

  async submit(pane: PaneId, text: string) {
    const entry = this.#panes.get(pane);
    if (!entry || entry.state.draftOrigin || entry.state.draft !== text) throw new Error(changed);
    const revision = entry.revision;
    await this.#send(pane, entry, text);
    if (this.#live(pane, entry) && entry.revision === revision) this.draft(pane, "");
  }

  async #send(pane: PaneId, entry: Conversation, text: string) {
    if (
      !this.#live(pane, entry) ||
      !this.#client ||
      !entry.receiver ||
      entry.state.view !== "chat" ||
      entry.state.pending ||
      entry.state.status !== "ready" ||
      entry.sending ||
      !text.trim()
    )
      throw new Error("The chat receiver is unavailable.");
    const messageId = ++this.#sequence;
    entry.sending = true;
    try {
      await this.#client.send(entry.receiver, text);
      if (this.#live(pane, entry)) this.#event(entry, "user", text, messageId);
    } catch (error) {
      if (error instanceof SessionCommandError && error.code) throw error;
      throw new SessionCommandError({
        code: "unconfirmed",
        message: `The agent may have received the message. Check the conversation. ${detail(error)}`,
      });
    } finally {
      entry.sending = false;
    }
  }

  reconcile() {
    for (const [pane, entry] of this.#panes) {
      if (!this.#matches(pane, entry)) this.#forget(pane, entry);
    }
  }

  #forget(pane: PaneId, entry: Conversation) {
    this.#panes.delete(pane);
    if (entry.receiver)
      void this.#client?.close(entry.receiver).catch((error) => this.#report(detail(error)));
    void entry.controller.setChatInputLocked(false);
    for (const listener of this.#listeners) listener();
  }

  dispose() {
    for (const [pane, entry] of this.#panes) this.#forget(pane, entry);
    this.#listeners.clear();
  }
}
