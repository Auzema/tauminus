// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { inheritedConnection } from "@/features/hosts/host-edit.ts";
import type { SendReport } from "@/features/terminal/auto-input.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import type { RecordedCommand } from "@/features/terminal/recorder.ts";
import {
  suggestibleShell,
  type HistorySuggestionSource,
} from "@/features/complete/history-suggestion.ts";
import { type PaneId, paneIds } from "@/features/workspace/layout.ts";
import type { Opened, Tab } from "@/features/workspace/workspace.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { editableInput } from "@/features/snippets/snippets-store.ts";
import { type Capture, SendLimiter } from "@/features/triggers/captures-store.ts";
import type { FiredBatch, TriggerSource } from "@/features/terminal/trigger-watcher.ts";
import { visibleText } from "@/features/terminal/visible-text.ts";
import type { HighlightSource } from "@/features/terminal/highlighter.ts";
import {
  type CommandOutputsClient,
  type FullOutputSpec,
  type GridSize,
  type HistoryClient,
  type ProjectView,
  type SessionSpec,
  type FiredView,
  type TextClipboard,
  SessionCommandError,
} from "@/ipc/index.ts";
import type { SnippetTarget, WindowState, WorkbenchOptions } from "@/app/window-state.ts";
import {
  specFor,
  savedHostId,
  sessionHost,
  paneProjectPath,
} from "@/features/workspace/session-place.ts";
import type { Workbench } from "@/app/workbench.ts";

/** Characters of a fired line the app's notice shows. */
const NOTICE_CHARS = 160;

/** Terminal history, snippets, recordings and clipboard actions for this window. */
export class TerminalTools {
  get #state(): WindowState {
    return this.#app.getState();
  }

  readonly #app: Workbench;

  constructor(app: Workbench, options: WorkbenchOptions) {
    this.#app = app;
    this.#clipboard = options.clipboard;
    this.historyClient = options.history;
    this.outputsClient = options.commandOutputs;
  }

  /** Commands' full output, kept with their history entries (ADR 0048). */
  readonly outputsClient: CommandOutputsClient | undefined;

  /** Asks the backend to keep a pane's commands' full output; it decides. */
  watchOutputs(session: string, size: GridSize): void {
    this.outputsClient
      ?.watch(session, size)
      .catch((error: unknown) => console.warn("full output watch failed", error));
  }

  /** Shows a command's full output over the window. */
  openOutput(output: FullOutputSpec, title: string): void {
    this.#app.setState({ ...this.#state, outputViewer: { output, title } });
  }

  /**
   * Opens the vault over the window, then the output again: the vault's
   * dialog may sit under the viewer, so the viewer goes first.
   */
  unlockForOutput(): void {
    const shown = this.#state.outputViewer;
    if (!shown) return;
    this.closeOutput();
    this.#app.hostActions.unlockVaultThen(() => this.openOutput(shown.output, shown.title));
  }

  closeOutput(): void {
    // The viewer gives focus back to what opened it.
    this.#app.setState({ ...this.#state, outputViewer: undefined });
  }

  /** The focused pane's chosen or last command whose full output was kept. */
  openLastOutput(): boolean {
    const controller = this.#app.activeController();
    const block = controller?.outputTarget;
    if (!controller || !block) return false;
    controller.openBlockOutput(block.id);
    return true;
  }

  readonly #sends = new SendLimiter();

  readonly notices = new SendLimiter(5000, Number.POSITIVE_INFINITY, false);

  /** As the backend limits system notifications, so most calls are not made. */
  readonly #systemNotices = new SendLimiter(30_000, Number.POSITIVE_INFINITY, false);

  openCaptures(): void {
    this.#app.savedWorkspaces.closeStart(false);
    this.#app.setState({ ...this.#state, capturesOpen: true });
  }

  closeCaptures(): void {
    this.#app.setState({ ...this.#state, capturesOpen: false });
    this.#app.focusActivePane();
  }

  #stopHistoryPolicy: (() => void) | undefined;

  readonly #clipboard: TextClipboard | undefined;
  #lastBlockWrite: Promise<void> = Promise.resolve();

  readonly historyClient: HistoryClient | undefined;

  openFileInTerminal(project: ProjectView, path: string, reader: string | null = null): Opened {
    // No control sequence or command separator may come from a filename.
    if (/[\p{Cc}\p{Cf}]/u.test(path))
      return this.#app.say({
        ok: false,
        reason: "This path contains terminal control characters.",
      });
    if (project.host !== null) {
      const host = this.#app.hosts.getSnapshot().view.hosts.find((h) => h.id === project.host);
      const launch = host && specFor(host);
      if (!launch || typeof launch === "string" || launch.kind !== "host")
        return this.#app.say({ ok: false, reason: "This file needs a project SSH terminal." });
    }
    const opened = this.#app.tabs.newTerminalIn(project);
    const pane = this.#app.activeController();
    if (!opened.ok || !pane) return opened;
    // Encode filename bytes as data. The user's shell sees a fixed command
    // and an ASCII argument, even for quotes, dollar signs and spaces.
    const tab = this.#app.workspace.activeTab;
    let cancelled = false;
    const stopFocus = this.#app.workspace.subscribe(() => {
      if (this.#app.workspace.activeTab?.id !== tab?.id || this.#app.activeController() !== pane) {
        cancelled = true;
        stopFocus();
        stopStatus?.();
      }
    });
    let stopStatus: (() => void) | undefined;
    const send = (text: string) => {
      stopFocus();
      stopStatus?.();
      const current = this.#app.projects?.getSnapshot().projects.find((p) => p.id === project.id);
      if (
        !cancelled &&
        this.#app.activeController() === pane &&
        tab?.host === project.host &&
        current?.path === project.path &&
        current.host === project.host &&
        pane.getStatus().kind === "running" &&
        !pane.used &&
        !pane.atSecretPrompt
      )
        pane.type(text + "\r");
    };
    const ready = this.#app.terminalInput.readyFor(pane);
    let preparing = false;
    const whenRunning = () => {
      if (preparing || cancelled) return;
      preparing = true;
      void import("@/app/file-pager.ts")
        .then(({ filePagerCommand }) => filePagerCommand(project.path, path, reader))
        .then(send, () => {
          stopFocus();
          stopStatus?.();
          this.#app.toast("Could not prepare the file pager.");
        });
    };
    stopStatus = pane.subscribe(() => {
      const status = pane.getStatus().kind;
      if (status === "failed" || status === "exited" || status === "cached") {
        cancelled = true;
        stopFocus();
        stopStatus?.();
      } else if (!ready && status === "running") whenRunning();
    });
    if (ready)
      void ready.then((up) => {
        if (up !== undefined && pane.sessionId === up) whenRunning();
        else {
          stopFocus();
          stopStatus?.();
        }
      });
    else if (pane.getStatus().kind === "running") whenRunning();
    return opened;
  }

  /**
   * Does what the triggers one scan fired ask. Notify shows the app's
   * notice once a rule a scan, with the line (secrets hidden), at most every
   * 5 s, and asks the backend for a system one, which it words itself, at
   * most every 30 s. Capture keeps the lines. Send types its text as the
   * user would, at most every 2 s and five times a minute per rule and
   * pane, and only where `sendFromTrigger` may type.
   */
  onTriggers(
    paneId: string,
    controller: TerminalController,
    spec: SessionSpec | undefined,
    { prepared, fired, stillWaiting }: FiredBatch,
  ): void {
    const pane = controller.defaultTitle;
    const now = Date.now();
    const kept: Omit<Capture, "id">[] = [];
    // The last line each notify rule matched in this scan.
    const notified = new Map<number, FiredView>();
    for (const one of fired) {
      const trigger = prepared.triggers[one.rule];
      if (!trigger) continue;
      const { action } = trigger;
      const key = `${paneId}/${one.rule}/${trigger.name}`;
      if (action.kind === "notify") {
        notified.set(one.rule, one);
      } else if (action.kind === "capture") {
        kept.push({ at: now, rule: trigger.name, pane, text: one.text });
      } else if (action.kind === "send" && controller.canSendFromTrigger) {
        void this.#app.terminalInput.automaticInput.send(
          controller,
          "Trigger",
          () => {
            if (!controller.canSendFromTrigger) return;
            // Counted only when it could be sent.
            const allowed = this.#sends.allow(key, Date.now());
            if (allowed === "off") {
              this.#app.hosts.notify(
                `${trigger.name} sent too often on ${pane}; it is off in that pane until the rules change`,
              );
            }
            if (allowed === true)
              controller.sendFromTrigger(`${action.text}${action.enter ? "\r" : ""}`);
          },
          () => (stillWaiting?.() ?? true) && controller.canSendFromTrigger,
        );
      }
    }
    if (kept.length > 0) this.#app.captures.addMany(kept);
    for (const [rule, one] of notified) {
      const name = prepared.triggers[rule]?.name ?? "";
      const key = `${paneId}/${rule}/${name}`;
      if (this.notices.allow(key, now) === true) {
        const line = visibleText(one.text.slice(0, NOTICE_CHARS));
        // Quoted: the line is the host's, not the app's.
        this.#app.hosts.notify(`${name} on ${pane}: “${line}”`);
      }
      if (this.#systemNotices.allow(key, now) === true) {
        void this.#app.triggers?.client
          .notify(savedHostId(spec) ?? null, prepared.handle, rule)
          .catch((error: unknown) => console.warn("could not notify", error));
      }
    }
  }

  /** Where a pane's highlight rules come from: its saved host's, or the defaults. */
  highlightsFor(spec: SessionSpec | undefined): HighlightSource & TriggerSource {
    const client = this.#app.triggers?.client;
    const host = savedHostId(spec) ?? null;
    return {
      prepare: async () => {
        if (!client) return { handle: 0, styles: [], triggers: [] };
        try {
          return await client.prepare(host);
        } catch (error) {
          // A host deleted while its pane is open: the pane is a session
          // with no saved host now, and gets the defaults.
          if (host !== null && error instanceof SessionCommandError && error.code === "not_found") {
            return client.prepare(null);
          }
          throw error;
        }
      },
      scan: (handle, lines) => client?.scan(handle, lines) ?? Promise.resolve([]),
      fire: (handle, lines) => client?.fire(handle, lines) ?? Promise.resolve([]),
    };
  }

  /** Every pane matches again with the rules saved now. */
  refreshHighlights(): void {
    this.#sends.reset();
    this.notices.reset();
    this.#systemNotices.reset();
    this.#app.workspace.forEachTerminal((controller) => controller.refreshHighlights());
  }

  /** Open sessions, including temporarily unavailable panes, so a run can report each one. */
  snippetTargets(): SnippetTarget[] {
    const targets: SnippetTarget[] = [];
    for (const tab of this.#app.workspace.getSnapshot().tabs) {
      for (const pane of paneIds(tab.root)) {
        const controller = this.#app.workspace.terminal(pane);
        if (!controller) continue;
        const spec = controller.spec;
        const host = sessionHost(spec)?.id ?? savedHostId(spec);
        if (host === undefined && spec?.kind === "unavailable") continue;
        const title = tab.name || controller.title || controller.defaultTitle;
        const serialPort = spec?.kind === "serial" ? spec.port.path : undefined;
        targets.push({
          pane,
          host: host ?? null,
          label: serialPort ? `${title} (serial port ${serialPort})` : title,
          serialPort,
          project: paneProjectPath(spec, tab, this.#app.projects.getSnapshot().projects),
          session: controller.sessionId,
        });
      }
    }
    return targets;
  }

  chooseSnippet(id: string): void {
    const pane = this.#app.workspace.activeTab?.focused;
    const target = this.snippetTargets().find((item) => item.pane === pane);
    if (!target) return;
    this.#app.hostActions.openHostTools(target.host, false, "Terminal tools");
    const tools = this.#state.hostTools;
    if (tools)
      this.#app.setState({ ...this.#state, hostTools: { ...tools, snippet: { id, target } } });
  }

  /** Snapshot the session before rendering variables; a replacement stream cannot inherit a run. */
  async sendSnippet(
    target: SnippetTarget,
    text: string,
    paste: boolean,
    report: (row: { outcome: "sent" | "skipped"; reason: string; confirmId?: number }) => void,
    current: () => boolean,
  ): Promise<void> {
    const controller = this.#app.workspace.terminal(target.pane);
    const live = () =>
      current() &&
      controller?.sessionId === target.session &&
      this.#app.workspace.terminal(target.pane) === controller;
    if (
      !controller ||
      !live() ||
      target.session === undefined ||
      controller.getStatus().kind !== "running"
    ) {
      report({ outcome: "skipped", reason: "Session unavailable" });
      return;
    }
    if (this.#app.terminalInput.isStarting(controller)) {
      report({ outcome: "skipped", reason: "Startup snippets are still running" });
      return;
    }
    if (paste && !editableInput(text)) {
      report({
        outcome: "skipped",
        reason: "Edit the snippet to a single line without control characters before pasting",
      });
      return;
    }
    const observe = (entry: SendReport) =>
      report({
        outcome: entry.outcome,
        reason: entry.reason,
        ...(entry.confirmable && { confirmId: entry.id }),
      });
    await this.#app.terminalInput.automaticInput.send(
      controller,
      paste ? "Paste snippet" : "Snippet",
      () => controller.type(text),
      () => live() && this.#app.terminalInput.takesKeys(controller),
      true,
      true,
      false,
      undefined,
      [],
      observe,
    );
  }

  /**
   * Starts recording the focused pane, from what it shows now, or stops.
   * The very first recording makes the vault's recordings key, so a locked
   * vault is opened first; without a vault there is nothing to seal to.
   */
  async toggleRecording(pane = this.#app.workspace.activeTab?.focused): Promise<void> {
    const client = this.#app.recordings;
    const controller = pane ? this.#app.workspace.terminal(pane) : undefined;
    if (!client || !controller || !pane) return;
    const session = controller.sessionId;
    const recorded = controller.getRecording();
    if (session === undefined || (!recorded && controller.getStatus().kind !== "running")) {
      this.#app.hosts.notify("Only a running session can be recorded");
      return;
    }
    if (recorded) {
      try {
        await client.stop(session);
        if (controller.sessionId === session) controller.setRecording(undefined);
      } catch (error) {
        this.#app.hosts.notify(`Could not stop recording: ${messageOf(error)}`);
      }
      return;
    }
    const spec = controller.spec;
    const project =
      this.#app.workspace.getSharedSnapshot().tabs.find((tab) => paneIds(tab.root).includes(pane))
        ?.project ?? null;
    try {
      const sessionKey = await this.historySession(pane);
      if (this.#app.workspace.terminal(pane) !== controller || controller.sessionId !== session)
        return;
      const recording = await client.start(
        session,
        { cols: controller.terminal.cols, rows: controller.terminal.rows },
        controller.defaultTitle,
        savedHostId(spec) ?? null,
        controller.screenSnapshot(),
        project,
        sessionKey,
      );
      // The session may have ended meanwhile; its recording did with it.
      if (controller.sessionId === session && controller.getStatus().kind === "running") {
        controller.setRecording(recording);
        this.#watchRecordings();
      }
    } catch (error) {
      if (error instanceof SessionCommandError && error.code === "vault_locked") {
        this.#app.hostActions.unlockVaultThen(() => {
          if (
            this.#app.workspace.terminal(pane) === controller &&
            controller.sessionId === session &&
            !controller.getRecording()
          ) {
            void this.toggleRecording(pane);
          }
        });
      } else if (error instanceof SessionCommandError && error.code === "not_found") {
        this.#app.hosts.notify(
          "Recordings are sealed to the vault: create one first (Open the vault)",
        );
      } else {
        // It may record already, unknown to a page that could not ask.
        await this.resumeRecordings();
        if (!controller.getRecording())
          this.#app.hosts.notify(`Could not start recording: ${messageOf(error)}`);
      }
    }
  }

  /** Marks the panes whose sessions were being recorded before this page came. */
  async resumeRecordings(): Promise<void> {
    if (!this.#app.recordings) return;
    try {
      const active = await this.#app.recordings.active();
      if (active.length === 0) return;
      const bySession = new Map(active.map((one) => [one.session, one.recording]));
      this.#app.workspace.forEachTerminal((controller) => {
        const kept = controller.keptSession;
        const recording = kept === undefined ? undefined : bySession.get(kept);
        if (recording) controller.setRecording(recording);
      });
      this.#watchRecordings();
    } catch (error) {
      console.warn("could not read the active recordings", error);
    }
  }

  #recordingWatch: ReturnType<typeof setInterval> | undefined;

  /**
   * While a pane records, checks every few seconds that it still does: the
   * backend stops a recording the disk cannot keep up with, or one that
   * reached its size, and the pane's badge should say so.
   */
  #watchRecordings(): void {
    if (this.#recordingWatch !== undefined || !this.#app.recordings) return;
    const client = this.#app.recordings;
    this.#recordingWatch = setInterval(() => {
      const recording: TerminalController[] = [];
      this.#app.workspace.forEachTerminal((controller) => {
        if (controller.getRecording()) recording.push(controller);
      });
      if (recording.length === 0) {
        clearInterval(this.#recordingWatch);
        this.#recordingWatch = undefined;
        return;
      }
      client
        .active()
        .then((active) => {
          const live = new Set(active.map((a) => a.session));
          for (const controller of recording) {
            const session = controller.keptSession;
            if (session === undefined || !live.has(session)) {
              controller.setRecording(undefined);
            }
          }
        })
        .catch(() => {});
    }, 3000);
  }

  /** The history client, when this window keeps one. */
  get history(): HistoryClient | undefined {
    return this.historyClient;
  }

  putHistoryOnInput(pane: PaneId | undefined, session: string | undefined, text: string): void {
    const controller = pane === undefined ? undefined : this.#app.workspace.terminal(pane);
    if (
      !controller ||
      session === undefined ||
      controller.sessionId !== session ||
      !editableInput(text)
    ) {
      this.#app.hosts.notify("Command cannot be put on this input line");
      return;
    }
    void this.#app.terminalInput.automaticInput.send(
      controller,
      "Put on input line",
      () => controller.type(text),
      () =>
        controller.sessionId === session &&
        this.#app.activeController() === controller &&
        this.#app.terminalInput.takesKeys(controller),
      false,
      true,
    );
  }

  suggestionsFor(pane: PaneId, spec: SessionSpec | undefined): HistorySuggestionSource {
    const host = spec?.kind === "host" ? spec.hostId : "";
    const local = !spec || spec.kind === "local";
    // A default may have changed since launch. Without an explicit local
    // choice use only the running shell's integration announcement.
    const selected = spec?.kind === "local" ? spec.shell : undefined;
    return {
      current: (integratedShell) => {
        const tab = this.#app.workspace.activeTab;
        if (
          !this.historyClient?.recentCommands ||
          (!local && spec?.kind !== "host") ||
          !suggestibleShell(integratedShell ?? selected) ||
          !this.#app.vault.getSnapshot().status?.unlocked ||
          tab?.kind !== "terminal" ||
          tab.focused !== pane ||
          this.#app.terminalInput.isStarting(this.#app.workspace.terminal(pane)!)
        )
          return undefined;
        return host;
      },
      read: async () => {
        const history = await this.historyClient!.recentCommands!(host);
        const ids = new Set(
          this.#app.hosts.getSnapshot().view.hosts.find((h) => h.id === host)?.startup,
        );
        const library = this.#app.snippets?.getSnapshot();
        if (ids.size && library && !library.loaded && !library.error)
          await this.#app.snippets?.load();
        const snippets =
          this.#app.snippets
            ?.getSnapshot()
            .snippets.filter((s) => ids.has(s.id) && !s.variables.length)
            .map((s) => s.body) ?? [];
        return { history, snippets };
      },
      subscribe: (listener) => {
        // The workspace is constructed before its first pane.
        const stops = [
          this.#app.vault.subscribe(listener),
          this.#app.hosts.subscribe(listener),
          this.#app.workspace.subscribe(listener),
        ];
        if (this.#app.snippets) stops.push(this.#app.snippets.subscribe(listener));
        return () => {
          for (const stop of stops) stop();
        };
      },
    };
  }

  readonly #historyWindow = crypto.randomUUID();

  readonly #tabHistory = new Map<string, Set<string>>();

  /** Includes sessions whose pane exited or was removed while this tab stayed open. */
  async historySessionsForTab(tab: Tab): Promise<string[]> {
    const live = await Promise.all(paneIds(tab.root).map((pane) => this.historySession(pane)));
    return [
      ...new Set([
        ...(this.#tabHistory.get(tab.id) ?? []),
        ...live.filter((key): key is string => key !== null),
      ]),
    ];
  }

  #mayRecordHistory(host: string | undefined): boolean {
    if (!this.#app.settings.recordHistory) return false;
    if (host === undefined) return true;
    const { status, view, pendingDeletes } = this.#app.hosts.getSnapshot();
    const saved = view.hosts.find((candidate) => candidate.id === host);
    return (
      status === "ready" &&
      !!saved &&
      !pendingDeletes.has(host) &&
      (saved.settings.history ??
        inheritedConnection(view.groups, saved.group ?? "", []).history?.enabled ??
        true)
    );
  }

  /** Scopes a session to this app instance. */
  async historySession(paneId: PaneId): Promise<string | null> {
    const tab = this.#app.workspace
      .getSharedSnapshot()
      .tabs.find((candidate) => paneIds(candidate.root).includes(paneId));
    const retained = tab ? (this.#tabHistory.get(tab.id) ?? new Set<string>()) : undefined;
    if (retained && tab) this.#tabHistory.set(tab.id, retained);
    const id = this.#app.workspace.terminal(paneId)?.sessionId;
    if (id === undefined) return null;
    const key = `${this.#historyWindow}-${id}`;
    retained?.add(key);
    return key;
  }

  /**
   * Records against the pane that ran the command, even when another
   * project has focus; answers with the command's full output when the
   * backend kept it.
   */
  recorderFor(
    paneId: PaneId,
    spec: SessionSpec | undefined,
  ): ((entry: RecordedCommand) => Promise<FullOutputSpec | null>) | undefined {
    const host = savedHostId(spec);
    if (!this.#mayRecordHistory(host)) return undefined;
    const label =
      spec?.kind === "host" || spec?.kind === "telnet" || spec?.kind === "mosh"
        ? spec.label
        : "Local";
    const project =
      this.#app.workspace.getSharedSnapshot().tabs.find((tab) => paneIds(tab.root).includes(paneId))
        ?.project ?? null;
    const sessionKey = this.historySession(paneId);
    // The session that runs the command now; its full output is claimed there.
    const terminal = this.#app.workspace.terminal(paneId)?.sessionId ?? null;
    return (entry) =>
      sessionKey
        .then(async (session) => {
          if (!this.#mayRecordHistory(host)) return null;
          const result = await this.historyClient?.record({
            host: host ?? null,
            project,
            session,
            label,
            command: entry.command,
            output: entry.output,
            exit: entry.exit,
            started: Math.floor(entry.startedMs / 1000),
            terminal: entry.mark ? terminal : null,
            mark: entry.mark ?? null,
          });
          return result?.fullOutput ?? null;
        })
        .catch((error: unknown) => {
          console.warn("history record failed", error);
          return null;
        });
  }

  /** Puts `text` on the system clipboard. */
  async writeClipboardText(text: string): Promise<void> {
    if (!this.#clipboard) throw new Error("Clipboard unavailable");
    await this.#clipboard.writeText(text);
  }

  /** Start each block write after the previous one settles, across all panes and both controls. */
  writeBlockClipboardText(text: string): Promise<void> {
    const write = () => this.writeClipboardText(text);
    this.#lastBlockWrite = this.#lastBlockWrite.then(write, write);
    return this.#lastBlockWrite;
  }

  copyText(text: string): void {
    this.#clipboard?.writeText(text).catch((error: unknown) => console.warn("copy failed", error));
  }

  copySelection(): void {
    const selection = this.#app.activeController()?.terminal.getSelection();
    if (selection) {
      this.#clipboard
        ?.writeText(selection)
        .catch((error: unknown) => console.warn("copy failed", error));
    }
  }

  pasteClipboard(): void {
    const controller = this.#app.activeController();
    this.#clipboard
      ?.readText()
      // `paste` applies bracketed paste mode, so a shell does not run pasted lines.
      .then((text) => controller?.terminal.paste(text))
      .catch((error: unknown) => console.warn("paste failed", error));
  }

  watchHistoryPolicy(): void {
    const discardDisabled = () =>
      this.#app.workspace.forEachTerminal((pane) => {
        if (!this.#mayRecordHistory(savedHostId(pane.spec))) pane.discardPendingHistory();
      });
    const stopApp = this.#app.settings.onAppChange(discardDisabled);
    const stopHosts = this.#app.hosts.subscribe(discardDisabled);
    this.#stopHistoryPolicy = () => {
      stopApp();
      stopHosts();
    };
  }

  dispose(): void {
    clearInterval(this.#recordingWatch);
    this.#stopHistoryPolicy?.();
  }
  retainHistory(tabs: readonly Tab[]): void {
    for (const tabId of this.#tabHistory.keys())
      if (!tabs.some((tab) => tab.id === tabId)) this.#tabHistory.delete(tabId);
  }
}
