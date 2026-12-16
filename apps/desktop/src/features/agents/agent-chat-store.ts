// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import type { DiffNoteChatOutcome } from "@/features/inspector/diff-note-delivery.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { paneIds, type PaneId } from "@/features/workspace/layout.ts";
import { agentKeyId, type AgentKeyView } from "@/ipc/agents.ts";
import type { AgentChatClient, AgentChatEvent, ChatReceiver } from "@/ipc/agent-chat.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";
import type { DiffNoteVersionSpec } from "@/ipc/diff-notes.ts";
import type { ChatEvent } from "./chat/AgentChat.tsx";

interface PaneChatState {
  readonly identity: string;
  readonly view: "cli" | "chat";
  readonly pending: boolean;
  readonly status: "ready" | "failed";
  readonly error?: string | undefined;
  readonly draft: string;
  /** Copy only. A saved folder change retired the original receiver. */
  readonly recovery?: { folder: string | undefined; conversation: string };
  /** An unsent draft from another branch requires an explicit decision before reuse. */
  readonly draftOrigin?: string | undefined;
  readonly events: readonly ChatEvent[];
}

type ChatTerminal = Pick<
  TerminalController,
  "spec" | "setChatInputLocked" | "resumeFromChat" | "rememberConversation"
> &
  Partial<Pick<TerminalController, "subscribeSpec">>;

// A failed list cannot retire an existing receiver. Only a verified folder permits delivery.
type PaneContext = {
  controller: ChatTerminal;
  project: string;
} & ({ folder: string | undefined } | { unavailable: "unknown" | "changed" });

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
  if (shell.projects.getSnapshot().status !== "ready")
    return { controller, project, unavailable: "unknown" };
  const target = shell.diffNotes.resolveTargetProject(project);
  if (
    !target ||
    target.host !== spec.hostId ||
    (spec.folder && target.path && spec.folder !== target.path)
  )
    return { controller, project, unavailable: "changed" };
  return { controller, project, folder: target.path };
}

interface RawHandoff {
  turnError?: string;
  nextKey?: AgentKeyView;
  /** The native side restarted the same Chat after refusing this switch. */
  restored?: boolean;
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
  rawHandoff?: RawHandoff;
  receiverFailure?: string;
  lastRawReceiver?: ChatReceiver;
}

type DraftOwner = Pick<
  Conversation,
  "controller" | "project" | "conversation" | "key" | "state"
> & {
  resume?: RawHandoff;
};

const unavailable = (reason: string) => ({ available: false, reason, retryable: false });
const changed = "The selected agent session changed.";
const detail = (err: unknown) =>
  err instanceof Error ? err.message : "The agent did not respond.";
const batchKey = (versions: readonly DiffNoteVersionSpec[]) =>
  JSON.stringify(
    versions
      .map(({ id, revision }) => [id, revision] as const)
      .toSorted(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)),
  );

const historyLimit = 200;
const eventTextLimit = 64 * 1024;
const historyTextLimit = 256 * 1024;

/** One conversation per pane, including while its tab is unmounted. */
export class AgentChatStore {
  readonly #panes = new Map<PaneId, Conversation>();
  readonly #recovered = new Map<PaneId, DraftOwner>();
  readonly #retiringRaw = new WeakMap<ChatTerminal, RawHandoff>();
  readonly #listeners = new Set<() => void>();
  #sequence = 0;

  readonly #owner: (pane: PaneId) => PaneContext | undefined;
  readonly #report: (message: string) => void;
  readonly #client: AgentChatClient | undefined;

  constructor(
    lookup: (pane: PaneId) => PaneContext | undefined,
    report: (message: string) => void,
    client?: AgentChatClient,
  ) {
    this.#owner = lookup;
    this.#report = report;
    this.#client = client;
  }

  subscribe = (listener: () => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  snapshot = (pane: PaneId) => this.#panes.get(pane)?.state ?? this.#recovered.get(pane)?.state;

  protectsProject(project: string): boolean {
    for (const entry of this.#panes.values()) {
      const { view, pending, draft } = entry.state;
      if (entry.project === project && (view === "chat" || pending || draft)) return true;
    }
    return false;
  }

  #lookup(pane: PaneId) {
    const owner = this.#owner(pane);
    return owner && !("unavailable" in owner) ? owner : undefined;
  }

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

  #sameOwner(context: PaneContext, entry: DraftOwner | Conversation) {
    const spec = context.controller.spec;
    if (spec.kind !== "plain-agent" || !spec.key) return false;
    if (
      ("receiver" in entry || entry.state.recovery) &&
      spec.conversation?.id !== entry.conversation
    )
      return false;
    const resuming = "rawHandoff" in entry && !!entry.rawHandoff;
    return (
      context.controller === entry.controller &&
      context.project === entry.project &&
      (resuming || agentKeyId(spec.key) === agentKeyId(entry.key))
    );
  }

  #matches(context: PaneContext | undefined, entry: Conversation) {
    if (!context || !this.#sameOwner(context, entry)) return false;
    return "unavailable" in context
      ? context.unavailable === "unknown"
      : context.folder === entry.folder;
  }

  // Replies and acknowledgements belong to the existing owner, even during a list failure.
  #live(pane: PaneId, entry: Conversation) {
    return this.#panes.get(pane) === entry && this.#matches(this.#owner(pane), entry);
  }

  #update(entry: Conversation, change: Partial<PaneChatState>) {
    entry.state = { ...entry.state, ...change };
    for (const listener of this.#listeners) listener();
  }

  #event(
    entry: Conversation,
    kind: ChatEvent["kind"],
    text: string,
    id = ++this.#sequence,
    batch?: string,
  ) {
    const event = { id, kind, text: text.slice(0, eventTextLimit), ...(batch ? { batch } : {}) };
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
    if (entry && !this.#matches(context, entry)) {
      this.#retire(pane, entry);
      entry = undefined;
    }
    if (this.#recovered.has(pane) || this.#retiringRaw.has(controller)) return;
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
    delete current.receiverFailure;
    delete current.lastRawReceiver;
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
      if (accepted.generation !== event.generation) return;
      if (
        current.receiver !== accepted &&
        !(
          current.lastRawReceiver === accepted &&
          (event.kind === "error" || event.kind === "turnError") &&
          current.controller.spec.kind === "plain-agent" &&
          current.controller.spec.conversation?.id === current.conversation
        )
      )
        return;
      if (event.kind === "restored") {
        // A refused CLI return restarted the same verified conversation.
        delete current.receiverFailure;
        if (current.rawHandoff) current.rawHandoff.restored = true;
        this.#update(current, { status: "ready", error: undefined });
      } else if (event.kind === "error" || event.kind === "turnError") {
        const failure = event.text || "The structured process failed.";
        if (event.kind === "error") current.receiverFailure = failure;
        else if (current.rawHandoff) current.rawHandoff.turnError = failure;
        this.#event(current, "error", failure);
        if (event.kind === "error" || current.lastRawReceiver === accepted)
          this.#update(current, { status: "failed", error: current.receiverFailure ?? failure });
      } else if (event.kind === "closed") {
        this.#update(current, {
          status: "failed",
          error:
            current.receiverFailure ||
            event.text ||
            current.state.error ||
            "The structured process stopped.",
        });
      } else this.#event(current, "assistant", event.text);
    };
    try {
      await controller.setChatInputLocked(true);
      if (!this.#live(pane, current)) return;
      if (!this.#lookup(pane)) throw new Error("Reload the project list before opening Chat.");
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
    if (!entry?.receiver || entry.state.pending || !this.#matches(this.#lookup(pane), entry))
      return;
    const { spec: before } = entry.controller;
    if (entry.sending && before.kind === "plain-agent" && before.conversation?.cli === "opencode") {
      this.#report("Wait for the current OpenCode reply before returning to the CLI.");
      return;
    }
    entry.token = String(++this.#sequence);
    this.#update(entry, { pending: true, error: undefined });
    if (!this.#live(pane, entry)) return;
    const handoff: RawHandoff = {};
    entry.rawHandoff = handoff;
    // The controller publishes the launch key before resumeFromChat resolves.
    // Bind only the first instance published by this call, even on a reentrant update.
    const stop = entry.controller.subscribeSpec?.(() => {
      const spec = entry.controller.spec;
      if (spec.kind === "plain-agent" && spec.key && spec.key !== entry.key)
        handoff.nextKey ??= spec.key;
    });
    let resumed = false;
    try {
      await entry.controller.resumeFromChat(entry.receiver);
      resumed = true;
      if (!this.#live(pane, entry)) return;
      const spec = entry.controller.spec;
      if (spec.kind === "plain-agent" && spec.key) entry.key = spec.key;
      entry.lastRawReceiver = entry.receiver;
      delete entry.receiver;
      await entry.controller.setChatInputLocked(false);
      const failure = entry.receiverFailure ?? handoff.turnError;
      this.#update(entry, {
        view: "cli",
        status: failure ? "failed" : "ready",
        error: failure,
        pending: false,
      });
    } catch (error) {
      if (entry.rawHandoff === handoff) delete entry.rawHandoff;
      if (this.#live(pane, entry)) {
        // A restored Chat is usable again. Report why the CLI stayed closed.
        const reason = detail(error);
        this.#update(entry, { pending: false, error: handoff.restored ? undefined : reason });
        if (handoff.restored) this.#report(reason);
      }
    } finally {
      stop?.();
      if (entry.rawHandoff === handoff) delete entry.rawHandoff;
      const saved = this.#recovered.get(pane);
      if (saved?.resume === handoff)
        this.#reconcileDraft(pane, saved, resumed ? "resumed" : "refused");
      if (this.#retiringRaw.get(entry.controller) === handoff) {
        this.#retiringRaw.delete(entry.controller);
        // Only the surviving PTY may receive its buffered terminal replies.
        const current = resumed && this.#owner(pane)?.controller === entry.controller;
        await entry.controller.setChatInputLocked(false, current ? "resume" : "retire");
      }
    }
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
    const context = this.#lookup(pane);
    if (!context) return undefined;
    const entry = this.#panes.get(pane);
    if (!entry || !this.#matches(context, entry)) {
      const spec = context.controller.spec;
      if (
        context.project === project &&
        spec.kind === "plain-agent" &&
        spec.key &&
        spec.conversation
      )
        return {
          kind: "cli" as const,
          token: JSON.stringify([agentKeyId(spec.key), spec.conversation.id]),
          rawNoteConversation: this.#rawNoteConversation(spec),
        };
      return undefined;
    }
    if (entry.project !== project) return undefined;
    const kind = entry.state.view;
    const spec = entry.controller.spec;
    const token =
      kind === "cli" && spec.kind === "plain-agent"
        ? JSON.stringify([entry.token, spec.conversation?.id])
        : entry.token;
    return {
      kind,
      token,
      rawNoteConversation: kind === "cli" ? this.#rawNoteConversation(spec) : undefined,
    };
  }

  #rawNoteConversation(spec: ChatTerminal["spec"]) {
    if (
      spec.kind === "plain-agent" &&
      spec.hostId === null &&
      spec.key &&
      spec.conversation?.cli !== "opencode" &&
      this.#client?.rawNoteReceipt
    )
      return spec.conversation?.id;
    return undefined;
  }

  async rawNoteReceipt(
    project: string,
    pane: PaneId,
    token: string,
    session: number,
    text: string,
    versions: readonly DiffNoteVersionSpec[],
  ) {
    const context = this.#lookup(pane);
    const spec = context?.controller.spec;
    const recovery = this.#recovered.get(pane)?.state.recovery;
    if (
      (recovery && recovery.folder !== context?.folder) ||
      this.current(project, pane)?.token !== token ||
      spec?.kind !== "plain-agent" ||
      !spec.key ||
      !spec.conversation
    )
      throw new Error(changed);
    // OpenCode keeps no Chat delivery journal for a later Raw receipt.
    if (
      spec.hostId !== null ||
      spec.conversation.cli === "opencode" ||
      !this.#client?.rawNoteReceipt
    )
      return null;
    return this.#client.rawNoteReceipt(
      { key: spec.key, session, project, conversation: spec.conversation.id },
      text,
      versions,
    );
  }

  async send(
    project: string,
    pane: PaneId,
    token: string,
    text: string,
    noteVersions: readonly DiffNoteVersionSpec[],
  ): Promise<DiffNoteChatOutcome> {
    const entry = this.#panes.get(pane);
    if (entry?.project !== project || entry.token !== token) return { ok: false, reason: changed };
    try {
      const previousVersions = await this.#send(pane, entry, text, noteVersions);
      return previousVersions ? { ok: true, previousVersions } : { ok: true };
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

  async #send(
    pane: PaneId,
    entry: Conversation,
    text: string,
    noteVersions: readonly DiffNoteVersionSpec[] | null = null,
  ) {
    if (
      !this.#matches(this.#lookup(pane), entry) ||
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
      const previous = await this.#client.send(entry.receiver, text, noteVersions);
      const batch = noteVersions ? batchKey(noteVersions) : undefined;
      if (previous) {
        if (!batch || !previous.length)
          throw new Error("The receiver could not confirm the note revisions.");
        if (batchKey(previous) !== batch) return previous;
      }
      if (
        this.#live(pane, entry) &&
        (!batch || !entry.state.events.some((event) => event.batch === batch))
      )
        this.#event(entry, "user", text, messageId, batch);
      return undefined;
    } catch (error) {
      // Claude Code's delivery journal reconciles a retry. OpenCode keeps none.
      const spec = entry.controller.spec;
      const journal = spec.kind !== "plain-agent" || spec.conversation?.cli !== "opencode";
      if (journal || (error instanceof SessionCommandError && error.code)) throw error;
      throw new SessionCommandError({
        code: "unconfirmed",
        message: `The agent may have received the message. Check the conversation. ${detail(error)}`,
      });
    } finally {
      entry.sending = false;
    }
  }

  #reconcileDraft(pane: PaneId, saved: DraftOwner, result?: "resumed" | "refused") {
    const owner = this.#owner(pane);
    const resume = saved.resume;
    if (result) delete saved.resume;
    if (owner && this.#sameOwner(owner, saved)) return;
    const spec = owner?.controller.spec;
    if (
      resume &&
      result !== "refused" &&
      owner &&
      spec?.kind === "plain-agent" &&
      spec.hostId === null &&
      saved.key.hostId === null &&
      spec.key?.hostId === null &&
      saved.key.runtimeId === "pty" &&
      spec.key.runtimeId === "pty" &&
      spec.key.instance.startsWith("plain:") &&
      this.#sameOwner(owner, { ...saved, key: spec.key })
    ) {
      // Another spec listener may reconcile before our listener observes the key.
      // Only the successful reply can commit that change to the copy-only draft.
      if (!result && !resume.nextKey) return;
      if (resume.nextKey === spec.key) {
        if (result === "resumed") saved.key = spec.key;
        return;
      }
    }
    this.#recovered.delete(pane);
    for (const listener of this.#listeners) listener();
  }

  reconcile() {
    for (const [pane, saved] of this.#recovered) this.#reconcileDraft(pane, saved);
    for (const [pane, entry] of this.#panes) {
      if (!this.#matches(this.#owner(pane), entry)) this.#retire(pane, entry);
    }
  }

  #retire(pane: PaneId, entry: Conversation) {
    const owner = this.#owner(pane);
    const { controller, project, folder, state } = entry;
    if (
      state.draft &&
      owner &&
      this.#sameOwner(owner, entry) &&
      ("unavailable" in owner ? owner.unavailable === "changed" : owner.folder !== folder)
    ) {
      // A refresh from another window can bypass Change path. Publish the draft
      // before unlocking, since an exited background pane can be released on unlock.
      const conversation = state.draftOrigin ?? entry.conversation ?? "unverified CLI session";
      this.#recovered.set(pane, {
        controller,
        project,
        conversation: entry.conversation,
        key: entry.key,
        ...(entry.receiver && entry.rawHandoff ? { resume: entry.rawHandoff } : {}),
        state: {
          identity: JSON.stringify([project, conversation]),
          recovery: { folder, conversation },
          draft: state.draft,
          view: "cli",
          pending: false,
          status: "failed",
          events: [],
        },
      });
    }
    this.#forget(pane, entry);
  }

  #forget(pane: PaneId, entry: Conversation) {
    this.#panes.delete(pane);
    // A folder move can expose the terminal before its replacement opens.
    // Keep the lock with that return even when there is no draft to recover.
    const handoff = entry.receiver && entry.rawHandoff;
    if (handoff) this.#retiringRaw.set(entry.controller, handoff);
    if (entry.receiver)
      void this.#client?.close(entry.receiver).catch((error) => this.#report(detail(error)));
    if (!handoff) void entry.controller.setChatInputLocked(false, "retire");
    for (const listener of this.#listeners) listener();
  }

  dispose() {
    this.#recovered.clear();
    for (const [pane, entry] of this.#panes) this.#forget(pane, entry);
    this.#listeners.clear();
  }
}
