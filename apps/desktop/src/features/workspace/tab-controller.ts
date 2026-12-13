// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { TaskWorktreeView } from "@/ipc/projects.ts";
import type {
  AgentStartView,
  AnswerSpec,
  HostView,
  ProjectView,
  ProjectsClient,
  PromptKind,
  SessionClient,
  SessionSpec,
  SerialSpec,
  SessionKeyView,
} from "@/ipc/index.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import {
  type ClosingPane,
  type CloseImpact,
  closeImpact,
  isLive,
} from "@/features/workspace/close-tab.ts";
import {
  type Direction,
  type LayoutChoice,
  type PaneId,
  layoutReason,
  minSpan,
  paneIds,
  splitPane as splitLayout,
} from "@/features/workspace/layout.ts";
import {
  HOME_PROJECT,
  HOME_TERMINAL,
  type Opened,
  type Placement,
  type Tab,
} from "@/features/workspace/workspace.ts";
import { THIS_COMPUTER } from "@/features/hosts/host-nodes.ts";
import { indexTree, revealOf } from "@/features/hosts/host-tree.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { plainAgentSpec } from "@/app/agent-conversation.ts";
import type {
  CloseChoice,
  WindowState,
  LaunchPlace,
  NewTabTarget,
  TabLauncher,
  WorkbenchOptions,
} from "@/app/window-state.ts";
import {
  type TabPlace,
  placeKey,
  localSpec,
  plainSshSpec,
  specFor,
  sessionHost,
} from "@/features/workspace/session-place.ts";
import { asksUser } from "@/features/workspace/saved-workspaces.ts";
import type { Workbench } from "@/app/workbench.ts";

/** Why a split opens nothing when the panes would be under their minimum size. */
const NO_ROOM: Record<Direction, string> = {
  row: "No room for another pane side by side",
  column: "No room for another pane top and bottom",
};

/** Creates, places and closes the tabs of this window. */
const NO_FILES: readonly string[] = [];
const OPEN_FILES = new WeakMap<object, readonly string[]>();

export class TabController {
  get #state(): WindowState {
    return this.#app.getState();
  }

  readonly #app: Workbench;

  constructor(app: Workbench, options: WorkbenchOptions) {
    this.#app = app;
    this.#projects = options.projects;
    this.sessionClient = options.sessions;
    this.#defaultRuntime = options.defaultRuntime ?? (() => "plain");
  }

  /** The tab each project showed last, keyed by host and project. */
  readonly #lastTab = new Map<string, string>();

  /** Cancels an active SSH prompt raised by End process if the tab closes or disposes. */
  #cancelClosePrompt: (() => void) | undefined;

  /**
   * What New terminal makes on a host. No setting stores a host's default
   * runtime yet (spec 22.2, a host-scope setting), so a window without a
   * resolver opens a plain terminal. `tmux` makes a detached session and
   * attaches it.
   */
  readonly #defaultRuntime: (hostId: string) => "plain" | "tmux";

  readonly #projects: ProjectsClient | undefined;

  readonly sessionClient: SessionClient;

  /** The pane that fills the maximised tab: focus on another pane restores the tab. */
  #maximizedPane: PaneId | undefined;

  /** The room the panes of the shown tab have, once a tab has been drawn. */
  #workArea: { width: number; height: number } | undefined;

  /**
   * A pane the backend refused because its key is open already: the tab that
   * holds the key is selected, and this pane, which opened nothing, closes.
   * Only the pane goes: its siblings in a restored split stay, with the
   * space the pane held given to its neighbour, and the tab stays while any
   * pane is left. The last pane closes the tab.
   */
  alreadyOpen(paneId: PaneId, spec: SessionSpec, controller: TerminalController): void {
    const status = controller.getStatus();
    if (spec.kind !== "runtime" || status.kind !== "failed" || status.code !== "already_exists") {
      return;
    }
    const tab = this.#app.runtimeTabs.openTab(spec.hostId, spec.key);
    const own = this.#app.workspace
      .getSnapshot()
      .tabs.find((t) => paneIds(t.root).includes(paneId));
    if (!tab || tab.id === own?.id) {
      this.#app.hosts.notify(`${spec.label}: this session is already open`);
      return;
    }
    queueMicrotask(() => {
      this.#app.workspace.closePane(paneId, true);
      this.#app.workspace.activateTab(tab.id);
      this.#app.focusActivePane();
    });
  }

  /** A new session where a session that is gone was, an explicit choice. */
  newSessionFrom(paneId: PaneId, spec: SessionSpec): void {
    if (spec.kind !== "runtime" && spec.kind !== "runtime-new") return;
    this.opened(this.#app.runtimeTabs.newSession(paneId, spec.hostId, spec.label));
  }

  /**
   * Attaches the session `key` names on a saved host, in a tab. A key that is
   * open selects its tab and sends nothing to the backend. Never creates.
   * `placement` is where the tab belongs: the host's tabs by default. Says why
   * when it cannot open one. `origin` names the Herdr session and space the
   * tab came from, for its origin mark.
   */
  attachRuntimeSession(
    hostId: string,
    key: SessionKeyView,
    witness: number,
    placement?: Placement,
    origin?: { readonly session?: string; readonly space?: string },
  ): Opened {
    const host = this.#app.hosts.getSnapshot().view.hosts.find((h) => h.id === hostId);
    if (!host) return this.#app.say({ ok: false, reason: "The saved host is gone" });
    if (!Number.isSafeInteger(witness) || witness < 0) {
      return this.#app.say({ ok: false, reason: `${host.label}: the session is not one` });
    }
    const opened = this.#app.runtimeTabs.open(
      hostId,
      host.label,
      key,
      witness,
      placement ?? HOME_TERMINAL,
      origin,
    );
    if (opened.selected) this.#app.focusActivePane();
    return opened.selected ? opened : this.opened(opened);
  }

  /** Makes a detached session on a host and attaches it, an explicit choice. */
  newRuntimeSession(
    hostId: string,
    options: { name?: string; project?: ProjectView } = {},
  ): Opened {
    const host = this.#app.hosts.getSnapshot().view.hosts.find((h) => h.id === hostId);
    if (!host) return this.#app.say({ ok: false, reason: "The saved host is gone" });
    const spec = this.#newSessionSpec(host, options.project);
    return this.opened(
      this.#app.workspace.newTab(
        options.project
          ? { host: options.project.host, project: options.project.id, kind: "terminal" }
          : HOME_TERMINAL,
        options.name === undefined ? spec : { ...spec, name: options.name },
      ),
    );
  }

  #newSessionSpec(
    host: HostView,
    project: ProjectView | undefined,
  ): Extract<SessionSpec, { kind: "runtime-new" }> {
    return {
      kind: "runtime-new",
      hostId: host.id,
      label: host.label,
      ...(project?.path ? { folder: project.path } : {}),
      ...(project ? { project: project.id } : {}),
    };
  }

  /**
   * What a new terminal on a saved host opens: a plain connection, or, where
   * the host's default runtime is tmux, a detached session that is made and
   * attached.
   */
  #terminalSpec(
    host: HostView,
    project?: ProjectView,
    runtime?: "plain" | "tmux",
  ): SessionSpec | string {
    const plain = specFor(host);
    if (typeof plain === "string" || plain.kind !== "host") return plain;
    if ((runtime ?? this.#defaultRuntime(host.id)) !== "tmux") return plain;
    return this.#newSessionSpec(host, project);
  }

  agentRuntime(host: string | null, configured?: string): "plain" | "tmux" {
    if (host === null) return "plain";
    return configured === "plain" || configured === "tmux"
      ? configured
      : this.#defaultRuntime(host);
  }

  openPlainAgent(request: AgentStartView, label: string, hostLabel: string): Opened {
    return this.opened(
      this.#app.workspace.newTab(
        { host: request.hostId, project: request.projectId ?? HOME_PROJECT, kind: "agent" },
        plainAgentSpec(request, label, hostLabel),
        request.folder ? { folder: request.folder } : undefined,
      ),
    );
  }

  /** The control client of the focused pane, or `pty` when tmux draws it. */
  focusedRuntime(): { kind: "control"; control: number } | { kind: "pty" } | undefined {
    return this.#app.runtimeTabs.focused();
  }

  /** Detach the focused control-mode tab on purpose; it stays, detached. */
  detachRuntime(): void {
    const focused = this.#app.workspace.activeTab?.focused;
    const done = focused === undefined ? undefined : this.#app.runtimeTabs.detach(focused);
    done?.catch((error: unknown) => this.#app.hosts.notify(`tmux: ${messageOf(error)}`));
  }

  /** Open full tmux view for the focused control-mode tab: tmux's own client in a PTY. */
  openFullTmuxView(): void {
    const tab = this.#app.workspace.activeTab;
    if (!tab) return;
    this.#app.runtimeTabs
      .openFullView(tab.id)
      .catch((error: unknown) => this.#app.hosts.notify(`tmux: ${messageOf(error)}`));
  }

  /** The focused tab is a detached session: it can attach again. */
  focusedDetached(): boolean {
    const focused = this.#app.workspace.activeTab?.focused;
    return focused !== undefined && this.#app.runtimeTabs.detachedPane(focused) !== undefined;
  }

  /** Attach the focused detached tab again, by its key and witness. */
  attachRuntimeAgain(): void {
    const focused = this.#app.workspace.activeTab?.focused;
    if (focused !== undefined) this.#app.runtimeTabs.attachAgain(focused);
  }

  /** Opens the chosen port in Home on This computer. */
  openSerial(port: SerialSpec): void {
    this.#app.serialPicker.setOpen(false);
    this.connect({ kind: "serial", port });
  }

  /**
   * Where the host tree lists a tab: under the host its sessions run on
   * (rule H1). A tab kept in Home whose panes all reach one saved host
   * lists under that host, with no project there. The tab model needs a
   * project, and Home is on This computer only, so a connection keeps Home
   * as its placement until the host has projects (M2-08). O(panes).
   */
  tabPlace(tab: Tab): TabPlace {
    if (tab.host !== null) return { host: tab.host, project: tab.project };
    const reached = paneIds(tab.root).map((id) =>
      sessionHost(this.#app.workspace.terminal(id)?.spec),
    );
    const first = reached[0];
    if (!first || reached.some((host) => host?.id !== first.id)) {
      return { host: null, project: tab.project };
    }
    return { host: first.id, project: null, hostLabel: first.label };
  }

  /**
   * Selects a project from the host tree: shows the tab it showed last, else
   * its first tab, else marks it picked. A project's tabs are the ones the
   * tree lists under it. O(P) for P panes.
   */
  selectProject(project: ProjectView): void {
    const { tabs } = this.#app.workspace.getSnapshot();
    const mine = tabs.filter((t) => {
      const place = this.tabPlace(t);
      return place.host === project.host && place.project === project.id;
    });
    const last = this.#lastTab.get(placeKey(project.host, project.id));
    const tab = mine.find((t) => t.id === last) ?? mine[0];
    if (tab) {
      this.showTab(tab.id);
      return;
    }
    this.#app.savedWorkspaces.noteRecent(project.id);
    // Its strip is empty, so no tab of another project stays shown, or
    // takes the keys meant for the shown one.
    this.#app.workspace.deactivate();
    this.#app.setState({ ...this.#state, pickedProject: project.id, pickedHost: undefined });
  }

  /**
   * Shows a tab the user chose and focuses its pane. A picked project gives
   * way, also when the tab was active already and the workspace sees no
   * change.
   */
  showTab(tabId: string): void {
    this.#app.workspace.activateTab(tabId);
    if (this.#app.workspace.activeTab?.id !== tabId) return;
    if (this.#state.pickedProject !== undefined) {
      this.#app.setState({ ...this.#state, pickedProject: undefined });
    }
    this.#app.focusActivePane();
  }

  /**
   * Shows the open tab of a session and focuses the pane that draws tmux pane
   * `%pane`, whichever pane of the tab had focus. A window under the bar is
   * shown first. With `pane` unknown the tab keeps its own focus. False when
   * the key has no open tab.
   */
  showSessionPane(hostId: string, key: SessionKeyView, pane: number | null): boolean {
    const current = this.#app.runtimeTabs.keyForAgentPane(hostId, key, pane);
    const tab = this.#app.runtimeTabs.openTab(hostId, current);
    if (!tab) return false;
    this.showTab(tab.id);
    if (pane === null) return true;
    void this.#app.runtimeTabs.paneFor(hostId, current, pane).then((found) => {
      // The person may have moved on while a window was shown: the focus
      // moves only while the tab is still the one shown.
      if (this.#app.workspace.activeTab?.id === tab.id) {
        if (found !== undefined) this.#app.workspace.focusPane(found);
        else this.#app.toast("The agent's pane could not be found in the open session");
      }
    });
    return true;
  }

  openPreview(project: Pick<ProjectView, "id" | "host">, rule?: string): void {
    const id = this.#app.workspace.openPreview({ project: project.id, host: project.host }, rule);
    if (id) {
      this.#app.savedWorkspaces.closeStart(false);
      this.showTab(id);
    }
  }

  showTabFromPalette(tabId: string): void {
    this.showTab(tabId);
    if (this.#app.workspace.activeTab?.id !== tabId) return;
    this.revealTab(tabId);
  }

  /** Opens the branches containing the tab and scrolls its row into view. */
  revealTab(tabId: string): void {
    const tab = this.#app.workspace.getSnapshot().tabs.find((entry) => entry.id === tabId);
    if (!tab) return;
    const place = this.tabPlace(tab);
    const index = indexTree(this.#app.projects.getSnapshot().projects, []);
    const { host, project } = revealOf(index, { id: tabId, ...place });
    this.#app.tree.reveal(host, project, tabId);
  }

  /**
   * Where a tab runs, as the close question and Session info say it: its
   * host, then its project's folder, else the project's name. O(H + P).
   */
  placeLabel(tab: Tab): string {
    const place = this.tabPlace(tab);
    const host =
      place.host === null
        ? "This computer"
        : (this.#app.hosts.getSnapshot().view.hosts.find((h) => h.id === place.host)?.label ??
          place.hostLabel ??
          "Saved host");
    const project = this.#app.projects
      .getSnapshot()
      .projects.find((p) => p.id === place.project && p.host === place.host);
    const where = project ? project.path || project.name : undefined;
    return where ? `${host}: ${where}` : host;
  }

  /**
   * Closes a tab, first asking when that ends or detaches what runs in it.
   * A tab whose sessions all ended or never opened closes at once. O(p).
   */
  requestCloseTab(tabId: string): void {
    const tab = this.#app.workspace.getSnapshot().tabs.find((t) => t.id === tabId);
    if (!tab) return;
    if (tab.kind === "preview") {
      const running =
        tab.host && tab.previewRule && this.#app.forwards?.isRunning(tab.host, tab.previewRule);
      this.#app.workspace.closeTab(tabId);
      // Describe the close itself. The user can stop the tunnel while the notice is visible.
      this.#app.toast(running ? "Preview closed without stopping the tunnel." : "Preview closed.");
      this.#app.focusActivePane();
      return;
    }
    const impact = this.tabCloseImpact(tab);
    if (!impact.ask) {
      this.#app.workspace.closeTab(tabId);
      this.#app.focusActivePane();
      return;
    }
    const endPanes = this.runtimeEndPanes(paneIds(tab.root));
    this.#app.setState({ ...this.#state, closing: { tabId, impact, endPanes } });
  }

  /**
   * Closes several tabs at once, as Close other tabs and Close all tabs do.
   * The tabs with nothing to lose close at once; the rest share one question,
   * which says what closing them ends or detaches. O(t * p).
   */
  requestCloseTabs(tabIds: readonly string[]): void {
    const asking: Tab[] = [];
    let tunnels = false;
    for (const tabId of tabIds) {
      const tab = this.#app.workspace.getSnapshot().tabs.find((t) => t.id === tabId);
      if (!tab) continue;
      if (tab.kind === "preview") {
        // As Close tab says, a preview's tunnel keeps running.
        tunnels ||= !!(
          tab.host &&
          tab.previewRule &&
          this.#app.forwards?.isRunning(tab.host, tab.previewRule)
        );
      } else if (this.tabCloseImpact(tab).ask) {
        asking.push(tab);
        continue;
      }
      this.#app.workspace.closeTab(tabId);
    }
    if (tunnels) this.#app.toast("Closing previews did not stop any tunnels.");
    const [first, ...rest] = asking;
    if (!first) {
      this.#app.focusActivePane();
      return;
    }
    const panes = asking.flatMap((tab) => paneIds(tab.root));
    const impact = closeImpact(panes.map((id) => this.closingPane(id)));
    const endPanes = this.runtimeEndPanes(panes);
    this.#app.setState({
      ...this.#state,
      closing: {
        tabId: first.id,
        ...(rest.length && { also: rest.map((t) => t.id) }),
        impact,
        endPanes,
      },
    });
  }

  /**
   * Closes the focused pane of the active tab, first asking as Close tab
   * does when that ends or detaches what runs in it. The last pane closes
   * its tab, so that question is Close tab's. O(p).
   */
  requestClosePane(): void {
    const tab = this.#app.workspace.activeTab;
    if (!tab) return;
    if (tab.root.kind === "pane") {
      this.requestCloseTab(tab.id);
      return;
    }
    const paneId = tab.focused;
    const impact = closeImpact([this.closingPane(paneId)], "pane");
    if (!impact.ask) {
      this.#app.workspace.closePane(paneId);
      this.#app.focusActivePane();
      return;
    }
    const endPanes = this.runtimeEndPanes([paneId]);
    this.#app.setState({ ...this.#state, closing: { tabId: tab.id, paneId, impact, endPanes } });
  }

  tabCloseImpact(tab: Tab): CloseImpact {
    return closeImpact(paneIds(tab.root).map((id) => this.closingPane(id)));
  }

  /** Saves the removal before closing the tabs the user confirmed. */
  async removeProject(project: ProjectView, confirmedTabs: readonly string[]): Promise<void> {
    await this.#app.projects.remove(project.id);
    for (const tab of this.#app.workspace.getSnapshot().tabs) {
      if (!confirmedTabs.includes(tab.id)) continue;
      const place = this.tabPlace(tab);
      if (place.host === project.host && place.project === project.id) {
        this.#app.workspace.closeTab(tab.id);
      }
    }
    this.#lastTab.delete(placeKey(project.host, project.id));
    if (this.#state.pickedProject === project.id) {
      this.#app.setState({ ...this.#state, pickedProject: undefined });
    }
  }

  /** One pane as the close question sees it. O(1). */
  closingPane(paneId: PaneId): ClosingPane {
    const terminal = this.#app.workspace.terminal(paneId);
    const status = terminal?.getStatus();
    const chat = this.#app.chat.snapshot(paneId);
    const detached =
      this.#app.runtimeTabs.isDetached(paneId) ||
      (terminal?.spec?.kind === "runtime" && terminal.spec.detached === true);
    return {
      spec: terminal?.spec,
      // The structured process owns the pane after its raw PTY exits, including during handoff.
      live: isLive(status?.kind) || chat?.view === "chat",
      hasChatDraft: Boolean(chat?.draft),
      cached: status?.kind === "cached" || (status?.kind === "failed" && status.afterLoss === true),
      ...(detached ? { detached: true } : {}),
    };
  }

  /**
   * Answers the close question: `cancel` keeps everything open, `detach` or
   * `close` closes the tab or pane (detaching persistent sessions), and `end`
   * ends each distinct live runtime session on the host before closing.
   */
  async answerCloseTab(choice: CloseChoice): Promise<void> {
    const closing = this.#state.closing;
    if (!closing || closing.ending) return;
    if (choice === "cancel") {
      this.#app.setState({ ...this.#state, closing: undefined });
      this.#app.focusActivePane();
      return;
    }
    const finishClose = () => {
      if (closing.paneId !== undefined) this.#app.workspace.closePane(closing.paneId);
      else
        for (const id of [closing.tabId, ...(closing.also ?? [])]) this.#app.workspace.closeTab(id);
      this.#app.focusActivePane();
    };
    if (choice === "detach" || choice === "close") {
      this.#app.setState({ ...this.#state, closing: undefined });
      finishClose();
      return;
    }
    const closingIds = new Set([closing.tabId, ...(closing.also ?? [])]);
    const closingTabs = this.#app.workspace.getSnapshot().tabs.filter((t) => closingIds.has(t.id));
    const currentPanes =
      closing.paneId === undefined
        ? this.runtimeEndPanes(closingTabs.flatMap((t) => paneIds(t.root)))
        : closingTabs.length
          ? this.runtimeEndPanes([closing.paneId])
          : [];
    const targets = new Set([...currentPanes, ...closing.endPanes]);
    if (targets.size === 0) {
      this.#app.setState({ ...this.#state, closing: undefined });
      finishClose();
      return;
    }
    this.#app.setState({ ...this.#state, closing: { ...closing, ending: true } });
    const stillMine = () => this.#state.closing?.endPanes === closing.endPanes;
    try {
      const seen = new Set<string>();
      for (const paneId of targets) {
        if (!stillMine()) return;
        const terminal = this.#app.workspace.terminal(paneId);
        if (terminal?.spec.kind === "runtime-new") {
          const { label } = terminal.spec;
          // oxlint-disable-next-line no-await-in-loop -- a create may already own a host session
          await terminal.waitForOpenOrPrompt();
          if (!stillMine()) return;
          if (terminal.spec.kind === "runtime-new") {
            this.#app.toast(`${label}: could not confirm the session ended; the next scan decides`);
            this.#app.setState({ ...this.#state, closing: undefined });
            this.#app.focusActivePane();
            return;
          }
        }
        const key = this.#app.runtimeTabs.sessionKeyOf(paneId);
        if (key === undefined || seen.has(key)) continue;
        seen.add(key);
        // oxlint-disable-next-line no-await-in-loop -- end sessions sequentially so SSH prompts never overlap
        const outcome = await this.#app.runtimeTabs.end(paneId, (prompt, withdrawn) =>
          this.#askClosePrompt(closing, prompt, withdrawn),
        );
        if (outcome.kind === "cancelled" || outcome.kind === "failed") {
          if (stillMine()) {
            this.#app.setState({ ...this.#state, closing: undefined });
            this.#app.focusActivePane();
          }
          return;
        }
      }
      if (!stillMine()) return;
      this.#app.setState({ ...this.#state, closing: undefined });
      finishClose();
    } finally {
      if (stillMine() && this.#state.closing?.ending) {
        this.#cancelClosePrompt?.();
        this.#app.setState({ ...this.#state, closing: undefined });
      }
    }
  }

  /**
   * Live runtime panes, including creates whose verified key has yet to arrive. O(p).
   */
  runtimeEndPanes(candidates: readonly PaneId[]): PaneId[] {
    const targets: PaneId[] = [];
    for (const paneId of candidates) {
      const terminal = this.#app.workspace.terminal(paneId);
      const spec = terminal?.spec;
      if (!terminal || !isLive(terminal.getStatus().kind)) continue;
      if (spec?.kind !== "runtime" && spec?.kind !== "runtime-new") continue;
      if (
        this.#app.runtimeTabs.isDetached(paneId) ||
        (spec.kind === "runtime" && spec.detached === true)
      ) {
        continue;
      }
      targets.push(paneId);
    }
    return targets;
  }

  #askClosePrompt(
    token: { readonly tabId: string; readonly paneId?: PaneId },
    prompt: PromptKind,
    withdrawn?: AbortSignal,
  ): Promise<AnswerSpec> {
    const current = this.#state.closing;
    if (
      withdrawn?.aborted ||
      !current ||
      current.tabId !== token.tabId ||
      current.paneId !== token.paneId
    ) {
      return Promise.resolve({ kind: "cancel" });
    }
    return new Promise((resolve) => {
      let settled = false;
      const respond = (answer: AnswerSpec) => {
        if (settled) return;
        settled = true;
        if (this.#cancelClosePrompt === cancel) this.#cancelClosePrompt = undefined;
        const state = this.#state.closing;
        if (
          state &&
          state.tabId === token.tabId &&
          state.paneId === token.paneId &&
          state.prompt?.answer === respond
        ) {
          const { prompt: _cleared, ...rest } = state;
          this.#app.setState({ ...this.#state, closing: rest });
        }
        resolve(answer);
      };
      const cancel = () => respond({ kind: "cancel" });
      this.#cancelClosePrompt = cancel;
      withdrawn?.addEventListener("abort", cancel, { once: true });
      this.#app.setState({
        ...this.#state,
        closing: { ...current, prompt: { prompt, answer: respond } },
      });
    });
  }

  /**
   * Shows only the focused pane of a split tab, or all its panes again. The
   * layout, its sizes and every session stay as they are. O(1).
   */
  toggleMaximize(tabId: string | undefined = this.#app.workspace.activeTab?.id): void {
    if (tabId === undefined) return;
    const tab = this.#app.workspace.getSnapshot().tabs.find((t) => t.id === tabId);
    if (!tab) return;
    if (this.#state.maximized === tabId) {
      this.#app.setState({ ...this.#state, maximized: undefined });
    } else if (tab.root.kind === "split") {
      // A question in a pane it would hide would go unseen.
      const asking = paneIds(tab.root).some(
        (pane) => pane !== tab.focused && asksUser(this.#app.workspace.terminal(pane)),
      );
      if (asking) {
        this.#app.toast("Another pane in this tab is waiting for an answer");
        return;
      }
      this.#maximizedPane = tab.focused;
      this.#app.setState({ ...this.#state, maximized: tabId });
    }
    this.#app.focusActivePane();
  }

  /**
   * The layout menu's choice for the active tab: Single maximises the
   * focused pane, keeping the others running; any other choice shows every
   * pane, arranged that way. A choice that does not fit changes nothing.
   */
  setLayout(choice: LayoutChoice): void {
    const tab = this.#app.workspace.activeTab;
    if (!tab || layoutReason(choice, paneIds(tab.root).length) !== undefined) return;
    const maximized = this.#state.maximized === tab.id;
    if (choice === "single") {
      if (!maximized && tab.root.kind === "split") this.toggleMaximize(tab.id);
      return;
    }
    if (maximized) this.#app.setState({ ...this.#state, maximized: undefined });
    this.#app.workspace.arrange(choice);
    this.#app.focusActivePane();
  }

  /**
   * The split shortcut: a tab of one pane splits to the right, a split tab
   * takes its next layout (Side by Side, Stacked, Grid, Main and Side).
   */
  nextLayout(): Opened {
    const tab = this.#app.workspace.activeTab;
    if (!tab) return this.#app.say({ ok: false, reason: "No tab is open" });
    if (tab.root.kind === "pane") return this.splitPane("row");
    if (this.#state.maximized === tab.id)
      this.#app.setState({ ...this.#state, maximized: undefined });
    this.#app.workspace.cycleLayout();
    this.#app.focusActivePane();
    return { ok: true };
  }

  /** Equalize Sizes: the active tab's panes back to even shares. */
  equalize(): void {
    this.#app.workspace.equalize();
    this.#app.focusActivePane();
  }

  /** Shows the Session info of a tab, or hides it with `undefined`. */
  showSessionInfo(tabId: string | undefined): void {
    if (this.#state.sessionInfo === tabId) return;
    this.#app.setState({ ...this.#state, sessionInfo: tabId });
    if (tabId === undefined) this.#app.focusActivePane();
  }

  /** Shows the Share session dialog of a tab, or hides it with `undefined`. */
  /**
   * Selects the project's file tab (`behind` false) or one of its terminal
   * tabs (`behind` true): the open file covers the work area or steps back.
   */
  setFileBehind(projectId: string, behind: boolean): void {
    const { filesBehind } = this.#state;
    if (filesBehind.has(projectId) === behind) return;
    const next = new Set(filesBehind);
    if (behind) next.add(projectId);
    else next.delete(projectId);
    this.#app.setState({ ...this.#state, filesBehind: next });
  }

  /**
   * Changes the project's file tabs: `keep` makes `path` a kept tab (no
   * longer the preview), `preview` makes it the preview tab in place of the
   * last one, and `drop` closes its tab.
   */
  fileTab(projectId: string, path: string, change: "keep" | "preview" | "drop"): void {
    const now = this.#state.fileTabs.get(projectId) ?? { kept: [] };
    const has = now.kept.includes(path);
    let kept = now.kept;
    let preview = now.preview;
    if (change === "keep") {
      if (!has) kept = [...kept, path];
      if (preview === path) preview = undefined;
    } else if (change === "preview") {
      if (has) return;
      preview = path;
    } else {
      kept = kept.filter((p) => p !== path);
      if (preview === path) preview = undefined;
    }
    if (kept === now.kept && preview === now.preview) return;
    const next = new Map(this.#state.fileTabs);
    if (kept.length || preview !== undefined) next.set(projectId, { kept, preview });
    else next.delete(projectId);
    this.#app.setState({ ...this.#state, fileTabs: next });
  }

  /**
   * The project-relative paths of a project's file tabs, kept ones first
   * and the preview last: what the Files tree marks as open. Read with
   * `shell.subscribe`; the set changes only with the window state. O(f).
   */
  openFiles(projectId: string): readonly string[] {
    const tabs = this.#state.fileTabs.get(projectId);
    if (!tabs) return NO_FILES;
    const { kept, preview } = tabs;
    if (preview === undefined || kept.includes(preview)) return kept;
    // The same array while the tabs are the same, so it can be a snapshot.
    let paths = OPEN_FILES.get(tabs);
    if (!paths) {
      paths = [...kept, preview];
      OPEN_FILES.set(tabs, paths);
    }
    return paths;
  }

  showShare(tabId: string | undefined): void {
    if (this.#state.sharing === tabId) return;
    this.#app.setState({ ...this.#state, sharing: tabId });
    if (tabId === undefined) this.#app.focusActivePane();
  }

  /**
   * Opens a terminal tab in a project: a shell of This computer in its
   * folder, or a connection to its saved host. `shell`, a path
   * {@link localShells} listed, starts that shell instead of the default
   * on This computer, for this session only. Says why when it cannot.
   */
  newTerminalIn(project: ProjectView, shell?: string, runtime?: "plain" | "tmux"): Opened {
    const placement: Placement = { host: project.host, project: project.id, kind: "terminal" };
    if (project.host === null) {
      return this.opened(this.#app.workspace.newTab(placement, localSpec(project.id, shell)));
    }
    const host = this.#app.hosts.getSnapshot().view.hosts.find((h) => h.id === project.host);
    const spec = host ? this.#terminalSpec(host, project, runtime) : "the host was deleted";
    if (typeof spec === "string") {
      const opened: Opened = { ok: false, reason: `${host?.label ?? project.name}: ${spec}` };
      return this.#app.say(opened);
    }
    return this.opened(
      this.#app.workspace.newTab(
        placement,
        spec.kind === "host" || spec.kind === "runtime-new"
          ? { ...spec, project: project.id }
          : spec,
      ),
    );
  }

  /**
   * New tab in the strip's place: a terminal in the shown project, a new
   * connection for a host's tabs listed with no project, also once the last
   * of them closed, else a local terminal. `shell` picks a shell of This
   * computer for this session only, as {@link newTerminalIn} does. Says why
   * when it cannot open one. O(H + P).
   */
  async newTabHere(shell?: string): Promise<Opened> {
    return this.#openTabTarget(this.#newTabTarget(), shell);
  }

  async #openTabTarget(target: NewTabTarget, shell?: string): Promise<Opened> {
    if (target.kind === "project") return this.newTerminalIn(target.project, shell);
    if (target.kind === "host") {
      const host = this.#app.hosts.getSnapshot().view.hosts.find((h) => h.id === target.hostId);
      const spec = host ? this.#terminalSpec(host) : "the host was deleted";
      if (typeof spec === "string") {
        return this.#app.say({ ok: false, reason: `${host?.label ?? target.hostLabel}: ${spec}` });
      }
      return this.connect(spec);
    }
    return this.newLocalTerminal(shell);
  }

  openTaskAgentPicker(opener: HTMLElement, project: ProjectView, task: TaskWorktreeView): void {
    const current = this.#currentProject(project);
    if (!task.identity || !current || current.path !== project.path) {
      this.#app.hosts.notify("The selected checkout changed. Reopen Task worktrees.");
      return;
    }
    const rect = opener.getBoundingClientRect();
    this.#app.setState({
      ...this.#state,
      tabLauncher: {
        at: { x: rect.left + 16, y: rect.bottom + 2, opener },
        target: { kind: "project", project },
        menuId: undefined,
        fromStrip: false,
        taskCheckout: {
          projectId: project.id,
          projectPath: project.path,
          branch: task.branch,
          path: task.path,
          identity: task.identity,
        },
      },
    });
  }

  openTabLauncher(opener: HTMLElement, project?: ProjectView, menuId?: string): void {
    if (this.#state.tabLauncher?.at.opener === opener) {
      this.closeTabLauncher(true);
      return;
    }
    const rect = opener.getBoundingClientRect();
    const at = { x: rect.left + 16, y: rect.bottom + 2, opener };
    const target = project ? ({ kind: "project", project } as const) : this.#newTabTarget();
    const checkFolder =
      target.kind === "project" && target.project.host === null && !target.project.home;
    const launcher: TabLauncher = {
      at,
      target,
      menuId,
      fromStrip: !project,
      ...(checkFolder && { worktreeUnavailable: "Checking the saved project folder…" }),
    };
    this.#app.setState({
      ...this.#state,
      navSheet: this.#app.windowLayout.isPhone ? false : this.#state.navSheet,
      tabLauncher: launcher,
    });
    if (checkFolder) void this.#refreshLauncherProject(launcher, target.project);
  }

  async #refreshLauncherProject(launcher: TabLauncher, project: ProjectView): Promise<void> {
    const loaded = await this.#app.projects.load({ keepOnError: true, refresh: true });
    if (this.#state.tabLauncher !== launcher) return;
    const current = this.#currentProject(project);
    const { at, menuId, fromStrip, target } = launcher;
    this.#app.setState({
      ...this.#state,
      tabLauncher: {
        at,
        menuId,
        fromStrip,
        target: loaded && current ? { kind: "project", project: current } : target,
        ...(!loaded && {
          worktreeUnavailable: "Could not verify the saved folder. Reopen New tab to retry.",
        }),
      },
    });
  }

  closeTabLauncher(refocus: boolean): void {
    const launcher = this.#state.tabLauncher;
    if (!launcher) return;
    this.#app.setState({ ...this.#state, tabLauncher: undefined });
    if (refocus) launcher.at.opener.focus();
  }

  /** Worktree creation uses the project and path named when New tab opened. */
  launcherWorktreeReason({ target, worktreeUnavailable }: TabLauncher): string | undefined {
    if (worktreeUnavailable) return worktreeUnavailable;
    if (target.kind !== "project" || target.project.home) {
      return "Select a saved project other than Home to create a task worktree.";
    }
    const current = this.#currentProject(target.project);
    if (!current || current.path !== target.project.path) {
      return "The project folder changed or was removed. Reopen New tab.";
    }
    return undefined;
  }

  openLauncherWorktree(launcher: TabLauncher): void {
    const reason = this.launcherWorktreeReason(launcher);
    if (reason) {
      this.#app.hosts.notify(reason);
      return;
    }
    if (launcher.target.kind === "project") {
      this.#app.setState({ ...this.#state, launcherWorktree: launcher.target.project });
    }
  }

  closeLauncherWorktree(): void {
    this.#app.setState({ ...this.#state, launcherWorktree: undefined });
  }

  /** Opens in the context named when the launcher was opened, checked again at activation. */
  async openLauncherShell(target: NewTabTarget, shell?: string): Promise<Opened> {
    const { unavailable } = this.launchPlace(target);
    if (unavailable) return this.#app.say({ ok: false, reason: unavailable });
    return this.#openTabTarget(target, shell);
  }

  /**
   * Where New tab opens, for the launcher's head (spec 7.2): the host, the
   * folder, and why nothing opens there when it cannot. O(H + P).
   */
  launchPlace(target: NewTabTarget): LaunchPlace {
    if (target.kind === "local") {
      const home = this.#app.projects.getSnapshot().projects.find((p) => p.id === HOME_PROJECT);
      return { host: THIS_COMPUTER, hostId: null, path: home?.path, unavailable: undefined };
    }
    const project = target.kind === "project" ? this.#currentProject(target.project) : undefined;
    const missing = target.kind === "project" && !project ? "This project was removed" : undefined;
    const hostId = target.kind === "project" ? target.project.host : target.hostId;
    const path = project?.path;
    if (hostId === null) {
      return { host: THIS_COMPUTER, hostId, path, unavailable: missing };
    }
    const { view, status } = this.#app.hosts.getSnapshot();
    const host = view.hosts.find((h) => h.id === hostId);
    if (!host) {
      const label = (target.kind === "host" ? target.hostLabel : undefined) ?? "Saved host";
      const state =
        status === "ready" ? "deleted" : status === "failed" ? "unavailable" : "loading";
      return { host: label, hostId, path, unavailable: `${label} is ${state}` };
    }
    const spec = specFor(host);
    const reason =
      typeof spec === "string" ? spec : this.#app.hostActions.disconnectedReason(hostId);
    const unavailable = reason === undefined ? missing : `${host.label}: ${reason}`;
    return { host: host.label, hostId, path, unavailable };
  }

  #currentProject(project: ProjectView): ProjectView | undefined {
    return this.#app.projects
      .getSnapshot()
      .projects.find((p) => p.id === project.id && p.host === project.host);
  }

  /** The project owning the active tab, or the picked project when no tab is active. */
  selectedProject(): ProjectView | undefined {
    const target = this.#newTabTarget();
    return target.kind === "project" ? target.project : undefined;
  }

  /** Where New tab opens. O(H + P). */
  #newTabTarget(): NewTabTarget {
    const active = this.#app.workspace.activeTab;
    const { pickedProject: picked, pickedHost } = this.#state;
    const projects = this.#app.projects.getSnapshot().projects;
    const shown = projects.find((p) => p.id === picked);
    const place: TabPlace | undefined = active
      ? this.tabPlace(active)
      : shown
        ? { host: shown.host, project: shown.id }
        : pickedHost && {
            host: pickedHost.id,
            project: null,
            ...(pickedHost.label === undefined ? {} : { hostLabel: pickedHost.label }),
          };
    const project =
      place?.project === null
        ? undefined
        : projects.find((p) => p.id === place?.project && p.host === place.host);
    if (project) return { kind: "project", project };
    if (place && place.project === null && place.host !== null) {
      return { kind: "host", hostId: place.host, hostLabel: place.hostLabel };
    }
    return { kind: "local" };
  }

  /** Connects to a saved host in a new tab, or says why it cannot. */
  connectHost(host: HostView): Opened {
    const spec = this.#terminalSpec(host);
    if (typeof spec === "string") {
      this.#app.hosts.notify(`${host.label}: ${spec}`);
      return { ok: false, reason: spec };
    }
    return this.connect(spec);
  }

  /**
   * Opens a session in a new tab in Home on This computer. At the pane
   * limit it opens nothing and says why.
   */
  connect(spec: SessionSpec): Opened {
    return this.opened(this.#app.workspace.newTab(HOME_TERMINAL, spec));
  }

  /**
   * Opens a shell of This computer in Home, whatever tab is active: the
   * Start row promises the home folder. At the pane limit it opens nothing
   * and says why.
   */
  openHomeTerminal(): Opened {
    return this.connect({ kind: "local", project: HOME_PROJECT });
  }

  /**
   * Opens a shell of This computer in a new terminal tab: in the active
   * tab's project when that tab is on This computer and the project is
   * still in the list, else in Home. A list that cannot be read leaves the
   * choice to the backend, which refuses a project that is gone. At the
   * pane limit it opens nothing and says why. The active tab is read again
   * once the list is in, since another tab may be active by then. Cost: one
   * list read, O(P) for P projects, when the tab is in a project other than
   * Home.
   */
  async newLocalTerminal(shell?: string): Promise<Opened> {
    const activeProject = (): string => {
      const active = this.#app.workspace.activeTab;
      return active?.host === null ? active.project : HOME_PROJECT;
    };
    let project = activeProject();
    if (project !== HOME_PROJECT && this.#projects) {
      const listed = await this.#projects.localTerminalProjectIds().catch(() => null);
      project = activeProject();
      const gone = listed !== null && project !== HOME_PROJECT && !listed.includes(project);
      if (gone) project = HOME_PROJECT;
    }
    const placement: Placement = { host: null, project, kind: "terminal" };
    return this.opened(this.#app.workspace.newTab(placement, localSpec(project, shell)));
  }

  /**
   * Splits the focused pane. At the pane limit it opens nothing and says
   * why.
   */
  splitPane(direction: Direction): Opened {
    const tab = this.#app.workspace.activeTab;
    if (tab && this.#workArea) {
      // The panes keep their minimum sizes: a split they cannot fit opens nothing.
      const next = splitLayout(tab.root, tab.focused, direction, "\u0000pane", "\u0000split");
      const room = direction === "row" ? this.#workArea.width : this.#workArea.height;
      if (minSpan(next, direction) > room) {
        return this.#app.say({ ok: false, reason: NO_ROOM[direction] });
      }
    }
    // The agent's launch is single-use. Split opens a shell beside it in the same place.
    const spec = this.#app.workspace.focusedSpec();
    let sibling: SessionSpec | undefined;
    if (spec?.kind === "plain-agent") {
      const project = spec.project ?? HOME_PROJECT;
      const folder = spec.folder ? { folder: spec.folder } : {};
      if (spec.hostId === null) {
        sibling = { kind: "local", project, ...folder };
      } else {
        const host = this.#app.hosts
          .getSnapshot()
          .view.hosts.find((item) => item.id === spec.hostId);
        const ssh = host && plainSshSpec(host);
        if (!ssh) return this.#app.say({ ok: false, reason: "The saved SSH host is unavailable." });
        sibling = { ...ssh, ...(project !== HOME_PROJECT && { project }), ...folder };
      }
    }
    // The new pane shows beside the others, so a maximised pane gives way.
    if (this.#state.maximized !== undefined)
      this.#app.setState({ ...this.#state, maximized: undefined });
    return this.opened(this.#app.workspace.split(direction, sibling));
  }

  opened(opened: Opened): Opened {
    if (opened.ok) this.#app.focusActivePane();
    return this.#app.say(opened);
  }

  /** Where the panes of the shown tab are drawn, in px; splits are judged against it. */
  setWorkArea = (space: { width: number; height: number }): void => {
    this.#workArea = space;
  };

  /**
   * A pane is watched while the user can see it: in the shown tab, and not
   * hidden by a maximised pane. The others collect activity. O(P), P ≤ 64.
   */
  syncWatched(): void {
    const { tabs, activeTabId } = this.#app.workspace.getSnapshot();
    const { maximized, unshownWindowActivity } = this.#state;
    if (unshownWindowActivity.size) {
      const retained = new Map(
        [...unshownWindowActivity].filter(
          ([id]) => id !== activeTabId && this.#app.workspace.tab(id),
        ),
      );
      if (retained.size !== unshownWindowActivity.size)
        this.#app.setState({ ...this.#state, unshownWindowActivity: retained });
    }
    for (const tab of tabs) {
      for (const pane of paneIds(tab.root)) {
        this.#app.workspace
          .terminal(pane)
          ?.setWatched(
            tab.id === activeTabId &&
              (this.#app.windowLayout.isPhone
                ? this.#app.agentActivity.phoneTerminalVisible && pane === tab.focused
                : maximized !== tab.id || pane === tab.focused),
          );
      }
    }
  }

  /**
   * A pane hidden by a maximised tab that asks a question (a password, a
   * failed connect, a paste) shows every pane again, so the
   * question is seen and can take focus. Focus stays where it was. O(p).
   */
  surface(paneId: PaneId): void {
    const { maximized } = this.#state;
    if (maximized === undefined) return;
    const tab = this.#app.workspace.getSnapshot().tabs.find((t) => t.id === maximized);
    if (!tab || tab.focused === paneId || !paneIds(tab.root).includes(paneId)) return;
    if (asksUser(this.#app.workspace.terminal(paneId))) {
      this.#app.setState({ ...this.#state, maximized: undefined });
    }
  }

  watchSelection(): void {
    // The tab each project showed last, and a picked project gives way to
    // the active tab once another tab becomes active. Closing the last tab
    // of a project leaves that project picked, so its strip stays empty
    // instead of showing another project's tabs; closing the last tab a
    // host lists with no project leaves that host picked. O(1) per change.
    let activeSeen: string | undefined;
    let placeSeen: TabPlace | undefined;
    this.#app.workspace.subscribe(() => {
      const active = this.#app.workspace.activeTab;
      if (active?.id === activeSeen) return;
      const left = this.#app.workspace.getSnapshot().tabs.some((t) => t.id === activeSeen)
        ? undefined
        : placeSeen;
      activeSeen = active?.id;
      // Keyed by where the tree lists the tab, as selectProject looks it up.
      const place = active ? this.tabPlace(active) : undefined;
      placeSeen = place;
      if (active && place && place.project !== null) {
        this.#lastTab.set(placeKey(place.host, place.project), active.id);
      }
      const picked = active === undefined ? (left?.project ?? undefined) : undefined;
      const host =
        active === undefined && left?.project === null && left.host !== null
          ? { id: left.host, label: left.hostLabel }
          : undefined;
      if (this.#state.pickedProject !== picked || this.#state.pickedHost?.id !== host?.id) {
        this.#app.setState({ ...this.#state, pickedProject: picked, pickedHost: host });
      }
    });
    // A maximised pane, a close question or Session info ends with its tab,
    // and a pane's close question with its pane; a maximised tab left with
    // one pane shows it as it is, and one whose focus moved to another pane
    // shows all its panes again. O(t + p) per change.
    this.#app.workspace.subscribe(() => {
      const { closing, maximized, sessionInfo, sharing } = this.#state;
      const tabOf = (id: string | undefined) =>
        id === undefined
          ? undefined
          : this.#app.workspace.getSnapshot().tabs.find((t) => t.id === id);
      const max = tabOf(maximized);
      const asked = closing && tabOf(closing.tabId);
      const next = {
        closing:
          asked && (closing.paneId === undefined || paneIds(asked.root).includes(closing.paneId))
            ? closing
            : undefined,
        maximized:
          max && max.root.kind === "split" && max.focused === this.#maximizedPane
            ? maximized
            : undefined,
        sessionInfo: tabOf(sessionInfo) ? sessionInfo : undefined,
        sharing: tabOf(sharing) ? sharing : undefined,
      };
      if (
        next.closing !== closing ||
        next.maximized !== maximized ||
        next.sessionInfo !== sessionInfo ||
        next.sharing !== sharing
      ) {
        if (closing && !next.closing) this.#cancelClosePrompt?.();
        this.#app.setState({ ...this.#state, ...next });
      }
    });
  }

  cancelClose(): void {
    this.#cancelClosePrompt?.();
  }
}
