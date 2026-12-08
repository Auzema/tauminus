// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { AgentKeyView } from "@/ipc/index.ts";
import { ACTIVITY_RANK } from "@/features/terminal/activity.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { isLive } from "@/features/workspace/close-tab.ts";
import { type PaneId, paneIds } from "@/features/workspace/layout.ts";
import type { Tab } from "@/features/workspace/workspace.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { rememberPaneConversation } from "@/app/agent-conversation.ts";
import { agentKeyId, type AgentRowView } from "@/ipc/agents.ts";
import type { WindowState } from "@/app/window-state.ts";
import type { Workbench } from "@/app/workbench.ts";
import { waitingForInput } from "./agents-list.ts";

/** Follows live agent sessions and marks the results shown in this window. */
export class AgentActivityController {
  get #state(): WindowState {
    return this.#app.getState();
  }

  readonly #app: Workbench;

  constructor(app: Workbench) {
    this.#app = app;
  }

  #stopConversations: (() => void) | undefined;

  /** Stops the Agents seen watcher. */
  #stopSeenWatch: (() => void) | undefined;

  /** The result keys a `seen` call is already in flight for, so none repeats. */
  readonly #seenPending = new Set<string>();

  /** Keys whose `seen` was rejected, with the result serial it was blocked at: not retried until the next tab change, visibility change or new result. */
  readonly #seenBlocked = new Map<string, string>();

  /** The shown session key the watcher last saw, so the session becoming shown clears the override once. */
  shownAgent: string | undefined;
  #phoneTerminalVisible = true;
  get phoneTerminalVisible(): boolean {
    return this.#phoneTerminalVisible;
  }

  setPhoneTerminalVisible(visible: boolean): void {
    if (this.#phoneTerminalVisible === visible) return;
    this.#phoneTerminalVisible = visible;
    this.#app.tabs.syncWatched();
    this.#app.setState({ ...this.#state });
  }

  #pendingNotices: AgentKeyView[] = [];

  queueNotification(key: AgentKeyView): void {
    if (this.#state.notificationTarget) this.#pendingNotices.push(key);
    else this.#app.setState({ ...this.#state, notificationTarget: key });
  }

  takeNotificationTarget(expected: AgentKeyView): boolean {
    if (this.#state.notificationTarget !== expected) return false;
    const { notificationTarget: _target, ...rest } = this.#state;
    const next = this.#pendingNotices.shift();
    this.#app.setState(next ? { ...rest, notificationTarget: next } : rest);
    return true;
  }

  setNeedsInputOpen(open: boolean): void {
    if (this.#state.needsInputOpen !== open)
      this.#app.setState({ ...this.#state, needsInputOpen: open });
  }

  #livePlainAgentKey(pane: PaneId): AgentKeyView | undefined {
    const terminal = this.#app.workspace.terminal(pane);
    const spec = terminal?.spec;
    return spec?.kind === "plain-agent" && isLive(terminal?.getStatus().kind)
      ? spec.key
      : undefined;
  }

  /** Route each report to its live pane, or to its session tab while another tmux window is shown. */
  #markAgentActivity(row: AgentRowView, activity: "waiting" | "error"): void {
    const plain = this.plainAgentPane(row.key);
    if (plain) {
      this.#app.workspace.terminal(plain.pane)?.markAgentActivity(activity);
      return;
    }
    const host = row.key.hostId;
    if (host === null) return;
    const key = this.#app.runtimeTabs.keyForAgentPane(host, row.key, row.pane);
    const tab = this.#app.runtimeTabs.openTab(host, key);
    if (!tab) return;
    const pane =
      row.pane === null || this.#app.runtimeTabs.runtimeInfo(tab.focused)?.path === "pty"
        ? this.#app.workspace.terminal(tab.focused)
        : paneIds(tab.root)
            .map((id) => this.#app.workspace.terminal(id))
            .find((terminal) => terminal?.tmuxPane === row.pane);
    if (pane) {
      pane.markAgentActivity(activity);
      return;
    }
    if (this.#app.workspace.activeTab?.id === tab.id) return;
    const marks = this.#state.unshownWindowActivity;
    if (ACTIVITY_RANK[activity] <= ACTIVITY_RANK[marks.get(tab.id) ?? "idle"]) return;
    this.#app.setState({
      ...this.#state,
      unshownWindowActivity: new Map(marks).set(tab.id, activity),
    });
  }

  /**
   * Finds the open tab and live pane carrying a plain agent's key. O(p).
   */
  plainAgentPane(key: AgentKeyView): { tab: Tab; pane: PaneId } | undefined {
    const id = agentKeyId(key);
    for (const tab of this.#app.workspace.getSnapshot().tabs) {
      for (const pane of paneIds(tab.root)) {
        const plain = this.#livePlainAgentKey(pane);
        if (!plain || agentKeyId(plain) !== id) continue;
        return { tab, pane };
      }
    }
    return undefined;
  }

  /**
   * Marks a finished result seen once the user is shown it: its tab is the
   * active tab with a live attached client and the window is visible. One
   * watcher for the whole app; a result already in flight is not sent twice,
   * and a failed attach marks nothing (there is no live client then). A
   * rejection is reported through the existing notify.
   */
  #startSeenWatch(): void {
    const agents = this.#app.agentSessions;
    if (!agents) return;
    /** The terminals of the active tab, each subscribed to `check` while shown. */
    const terminalSubs = new Map<TerminalController, () => void>();
    /** Guards against re-entry when a terminal notifies at subscribe time. */
    let checking = false;
    let noticePane: string | null | undefined = null;
    let focusUpdate = Promise.resolve();
    /** The canonical key text of the live session the active tab shows, or `undefined`. */
    const shownKey = (focusedOnly = false): AgentKeyView | undefined => {
      const tab = this.#app.workspace.activeTab;
      if (!tab) return undefined;
      const liveKey = (pane: PaneId): AgentKeyView | undefined => {
        const plain = this.#livePlainAgentKey(pane);
        if (plain) return plain;
        const runtime = this.#app.runtimeTabs.runtimeInfo(pane);
        if (runtime?.attachState !== "Attached") return undefined;
        if (runtime.path !== "control") return { hostId: runtime.hostId, ...runtime.key };
        const tmuxPane = this.#app.workspace.terminal(pane)?.tmuxPane;
        if (tmuxPane === undefined) return undefined;
        // A pane can move between sessions on the same tmux server.
        let sessionKey: AgentKeyView | undefined;
        for (const row of agents.backendRows()) {
          if (row.key.hostId !== runtime.hostId || row.key.instance !== runtime.key.instance)
            continue;
          if (row.pane === tmuxPane) return row.key;
          if (row.pane === null && row.key.runtimeId === runtime.key.runtimeId)
            sessionKey = row.key;
        }
        return sessionKey;
      };
      // The focused pane first; a tab that shows several panes falls back to
      // the others when the focused one holds no session.
      const focused = tab.focused;
      const focusedKey = liveKey(focused);
      if (
        focusedOnly ||
        this.#app.windowLayout.isPhone ||
        focusedKey !== undefined ||
        this.#state.maximized === tab.id
      )
        return focusedKey;
      for (const pane of paneIds(tab.root)) {
        if (pane === focused) continue;
        const text = liveKey(pane);
        if (text !== undefined) return text;
      }
      return undefined;
    };
    /**
     * Follows the terminals of the active tab: each is subscribed to `check`
     * while it is shown, so a status or attach change on a pane runs `check`.
     * Releases the ones no longer shown and adds the new ones.
     */
    const followTerminals = () => {
      const tab = this.#app.workspace.activeTab;
      const wanted = new Set<TerminalController>();
      if (tab) {
        for (const pane of paneIds(tab.root)) {
          const terminal = this.#app.workspace.terminal(pane);
          if (terminal) wanted.add(terminal);
        }
      }
      for (const [terminal, unsub] of terminalSubs) {
        if (!wanted.has(terminal)) {
          unsub();
          terminalSubs.delete(terminal);
        }
      }
      for (const terminal of wanted) {
        if (!terminalSubs.has(terminal)) {
          terminalSubs.set(terminal, terminal.subscribe(check));
        }
      }
    };
    const check = () => {
      if (checking) return;
      checking = true;
      try {
        followTerminals();
        const visible =
          this.#phoneTerminalVisible &&
          !this.#app.start.getSnapshot().open &&
          !(typeof document !== "undefined" && document.hidden);
        const selected = visible ? shownKey(true) : undefined;
        const selectedId = selected && agentKeyId(selected);
        if (selectedId !== noticePane) {
          noticePane = selectedId;
          focusUpdate = focusUpdate
            .then(() => agents.client.noticePane?.(selected ?? null))
            .catch((error: unknown) =>
              console.warn("Agent notification focus update failed", error),
            );
        }
        const shown =
          visible && (typeof document === "undefined" || document.hasFocus())
            ? (selected ?? shownKey())
            : undefined;
        const text = shown && agentKeyId(shown);
        // A different session became the shown one: retry blocked results, and
        // drop the memory-only unread override for the session now shown.
        if (text !== this.shownAgent) {
          this.shownAgent = text;
          this.#seenBlocked.clear();
          if (text !== undefined) {
            const row = agents.backendRows().find((r) => agentKeyId(r.key) === text);
            if (row) agents.clearUnread(row.key);
          }
        }
        if (text === undefined) return;
        for (const row of agents.backendRows()) {
          if (!row.unseen || (row.result !== "completed" && row.result !== "failed")) continue;
          const id = agentKeyId(row.key);
          if (id !== text) continue;
          const mark = JSON.stringify([agents.device, id]);
          if (
            this.#seenPending.has(mark) ||
            (this.#seenBlocked.has(mark) && this.#seenBlocked.get(mark) === row.resultSerial)
          )
            continue;
          const sent = row.resultSerial;
          this.#seenPending.add(mark);
          void agents
            .markShown(row.key, sent)
            .catch((error: unknown) => {
              this.#seenBlocked.set(mark, sent);
              this.#app.hosts.notify(`Could not mark the result seen: ${messageOf(error)}`);
            })
            .finally(() => {
              this.#seenPending.delete(mark);
              // A new result that arrived while this `seen` was in flight was
              // skipped above, so check again. Only check when the row's
              // result serial moved on from the one sent, so it does not loop
              // when nothing changed.
              const now = agents.backendRows().find((r) => agentKeyId(r.key) === id);
              if (now && now.resultSerial !== sent) check();
            });
        }
      } finally {
        checking = false;
      }
    };
    const onVisibility = () => {
      this.#seenBlocked.clear();
      check();
    };
    const unsubStart = this.#app.start.subscribe(check);
    let previous = new Map(agents.backendRows().map((row) => [agentKeyId(row.key), row]));
    const unsubStore = agents.subscribe(() => {
      const current = new Map(agents.backendRows().map((row) => [agentKeyId(row.key), row]));
      const before = previous;
      previous = current;
      for (const [id, row] of current) {
        if (row.stale) continue;
        const last = before.get(id);
        const asked =
          waitingForInput(row) &&
          (!last ||
            !waitingForInput(last) ||
            last.inputKind !== row.inputKind ||
            last.askedMs !== row.askedMs ||
            last.question !== row.question);
        const failed = row.result === "failed" && row.resultSerial !== last?.resultSerial;
        if (asked || failed) this.#markAgentActivity(row, asked ? "waiting" : "error");
      }
      check();
    });
    const unsubWorkspace = this.#app.workspace.subscribe(check);
    const unsubShell = this.#app.subscribe(check);
    const unsubTabs = this.#app.runtimeTabs.subscribe(check);
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisibility);
      window.addEventListener("focus", onVisibility);
    }
    this.#stopSeenWatch = () => {
      unsubStart();
      unsubStore();
      unsubWorkspace();
      unsubShell();
      unsubTabs();
      for (const unsub of terminalSubs.values()) unsub();
      terminalSubs.clear();
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisibility);
        window.removeEventListener("focus", onVisibility);
      }
    };
    check();
  }

  watchSessions(): void {
    this.#startSeenWatch();
    this.#stopConversations = this.#app.agentSessions?.subscribe(() => {
      this.#app.workspace.forEachTerminal((terminal, pane) =>
        rememberPaneConversation(this.#app, pane, terminal),
      );
    });
  }

  dispose(): void {
    this.#stopConversations?.();
    this.#stopSeenWatch?.();
  }
}
