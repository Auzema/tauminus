// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Action } from "@/features/keymap/keymap.ts";
import { LAYOUT_CHOICES, layoutReason, neighbor, paneIds } from "@/features/workspace/layout.ts";
import { splitReason } from "@/features/workspace/workspace.ts";
import type { ImportKind, RuntimeClient } from "@/ipc/index.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";

import type { Workbench } from "@/app/workbench.ts";

/** Where the palette lists a command. */
export type CommandGroup =
  | "Navigate"
  | "Terminal & agents"
  | "Project & sessions"
  | "Host tools"
  | "Settings";

export interface Command {
  /** A keymap action id, or a dotted id for a command no key is bound to. */
  id: string;
  label: string;
  /** Words the palette matches besides the label. */
  keywords: readonly string[];
  target?: string;
  group: CommandGroup;
  /** `undefined` when the command can run, else why it cannot. Read again on every run. */
  available?: () => string | undefined;
  /**
   * A key bound to it goes on to the terminal while it cannot run, as a
   * full-screen program or the shell may use the key.
   */
  keyPassesWhenUnavailable?: boolean;
  /** A key bound to it is left to a text field outside the terminal, which moves its caret with it. */
  keyLeftToFields?: boolean;
  run: () => void | Promise<void>;
}

type CommandResult =
  | { status: "ran" }
  | { status: "unavailable"; reason: string }
  | { status: "unknown" };

/**
 * Every command the window offers. One `run` serves keys, the palette, the
 * menu and buttons: it checks availability first and never runs a command
 * that reports a reason. O(1) per lookup, O(n) to list.
 */
export class CommandRegistry {
  readonly #commands = new Map<string, Command>();

  /** Adds a command. A second command under one id is a bug and throws. */
  register(command: Command): void {
    if (this.#commands.has(command.id))
      throw new Error(`command ${command.id} is registered twice`);
    this.#commands.set(command.id, command);
  }

  get(id: string): Command | undefined {
    return this.#commands.get(id);
  }

  has(id: string): boolean {
    return this.#commands.has(id);
  }

  /** In registration order. */
  list(): readonly Command[] {
    return [...this.#commands.values()];
  }

  /** The reason `id` cannot run now, `undefined` when it can or is unknown. */
  unavailableReason(id: string): string | undefined {
    return this.#commands.get(id)?.available?.();
  }

  /**
   * Whether a key bound to `id` should go on now: to the terminal while the
   * command cannot run, or to the text field outside a terminal it came from.
   */
  passesKey(id: string, target?: EventTarget | null): boolean {
    const command = this.#commands.get(id);
    if (command?.keyLeftToFields && isTextField(target)) return true;
    return Boolean(command?.keyPassesWhenUnavailable && command.available?.() !== undefined);
  }

  /**
   * Runs `id` unless its availability check returns a reason. A handler that
   * returns a promise is not awaited: a failure is logged, since no caller
   * can act on it.
   */
  run(id: string): CommandResult {
    const command = this.#commands.get(id);
    if (!command) return { status: "unknown" };
    return runCommand(command);
  }
}

/** Contextual palette entries use the same execution check as registered commands. */
export function runCommand(command: Command, beforeRun?: () => void): CommandResult {
  const reason = command.available?.();
  if (reason !== undefined) return { status: "unavailable", reason };
  beforeRun?.();
  const done = command.run();
  if (done) done.catch((error: unknown) => console.warn(`command ${command.id} failed`, error));
  return { status: "ran" };
}

/** The palette's import commands, and the source each reads. */
const IMPORTS = {
  "hosts.importPuttyExport": "puttyExport",
  "hosts.importSecureCrt": "secureCrt",
} as const satisfies Record<string, ImportKind>;

const NO_TAB = "No tab is open";
const NO_TERMINAL = "No terminal is open";
const COVERED = "The open file covers the terminal";

/** `undefined` when `have` is there, else the reason a command that needs it cannot run. */
const missing = (have: unknown, what: string) =>
  have ? undefined : `${what} is not available in this window`;

/**
 * Registers the keymap's actions and the frame's own commands on
 * `shell.commands`. The label of an action is the one the palette showed
 * before the registry; the handlers are the old `run` switch, one each.
 */
export function registerCommands(shell: Workbench): void {
  const { commands: registry, workspace: w } = shell;
  const add = (
    id:
      | Action
      | "app.startScreen"
      | "app.quit"
      | "palette.projects"
      | "layout.reset"
      | "workspace.saveAs"
      | "workspace.open"
      | "workspace.delete"
      | "device.view"
      | "workspace.retained",
    label: string | (() => string),
    group: CommandGroup,
    keywords: readonly string[],
    run: Command["run"],
    available?: Command["available"],
    target?: string,
  ) =>
    registry.register({
      id,
      get label() {
        return typeof label === "string" ? label : label();
      },
      group,
      keywords,
      run,
      ...(available ? { available } : {}),
      ...(target ? { target } : {}),
    });
  const needTab = () => (w.activeTab ? undefined : NO_TAB);
  const needTerminal = () => (shell.activeController() ? undefined : NO_TERMINAL);
  /** Runs `act`, then hands the keyboard back to the pane, as every pane command did. */
  const refocus =
    (act: () => void): Command["run"] =>
    () => {
      act();
      shell.focusActivePane();
    };

  add(
    "device.view",
    "View a local mobile emulator",
    "Host tools",
    ["android", "ios", "simulator", "device", "screen"],
    () => shell.setState({ ...shell.getState(), deviceViewOpen: true }),
    () => missing(shell.deviceView, "Local emulator view"),
    "This computer",
  );

  const needWorkspaces = () =>
    shell.savedWorkspaces.namedWorkspaces ? undefined : "Workspace storage is unavailable";
  add(
    "workspace.saveAs",
    "Save workspace as",
    "Project & sessions",
    ["layout"],
    () => shell.savedWorkspaces.setWorkspaceAction("save"),
    needWorkspaces,
  );
  add(
    "workspace.open",
    "Open workspace",
    "Project & sessions",
    ["layout", "restore"],
    () => shell.savedWorkspaces.setWorkspaceAction("open"),
    needWorkspaces,
  );
  add(
    "workspace.delete",
    "Delete workspace",
    "Project & sessions",
    ["layout", "remove"],
    () => shell.savedWorkspaces.setWorkspaceAction("delete"),
    needWorkspaces,
  );

  add(
    "workspace.retained",
    "Return to running terminal",
    "Project & sessions",
    ["workspace", "background", "previous", "close"],
    () => shell.savedWorkspaces.setWorkspaceAction("retained"),
    () =>
      w.getRetainedTerminals().length
        ? undefined
        : "No terminals from previous workspaces are running",
  );

  add("palette.open", "Show all commands", "Navigate", ["search", "find"], () =>
    shell.setPaletteOpen(true),
  );
  add(
    "palette.projects",
    "Find a project or tab",
    "Navigate",
    ["switch project", "switch tab"],
    () => shell.setPaletteOpen(true, "projects"),
  );
  add(
    "hosts.toggle",
    "Switch the sidebar between tree and rail",
    "Navigate",
    ["sidebar", "panel", "collapse", "expand", "hosts"],
    () => shell.windowLayout.toggleSidebar(),
  );
  add(
    "layout.reset",
    "Reset layout",
    "Navigate",
    ["sizes", "sidebar width", "inspector width", "splits", "default"],
    () => shell.windowLayout.resetLayout(),
  );
  add(
    "app.startScreen",
    "Open start screen",
    "Navigate",
    ["start", "home", "restore", "recent"],
    () => shell.savedWorkspaces.openStart(),
  );
  add(
    "app.settings",
    "Settings",
    "Settings",
    ["preferences", "options", "theme", "appearance"],
    () => shell.settings.open(),
    () => (shell.settings.available ? undefined : "Settings are not available in this window"),
    "App",
  );
  add("app.quit", "Quit Tauminus", "Navigate", ["exit", "close"], () =>
    shell.windowLifecycle.requestQuit(),
  );

  add(
    "tab.new",
    "New local terminal",
    "Terminal & agents",
    ["tab", "terminal", "shell", "local", "new tab"],
    async () => {
      await shell.tabs.newLocalTerminal();
    },
    undefined,
    "This computer",
  );
  add(
    "tab.close",
    "Close tab",
    "Project & sessions",
    [],
    // Asks first when that ends what runs in the tab; the answer refocuses.
    () => {
      const tab = w.activeTab;
      if (tab) shell.tabs.requestCloseTab(tab.id);
    },
    needTab,
  );
  add(
    "tab.next",
    "Next tab",
    "Project & sessions",
    [],
    refocus(() => w.cycleTab(1)),
    needTab,
  );
  add(
    "tab.previous",
    "Previous tab",
    "Project & sessions",
    [],
    refocus(() => w.cycleTab(-1)),
    needTab,
  );
  add(
    "tab.moveLeft",
    "Move tab left",
    "Project & sessions",
    ["reorder"],
    refocus(() => w.moveActiveTab(-1)),
    needTab,
  );
  add(
    "tab.moveRight",
    "Move tab right",
    "Project & sessions",
    ["reorder"],
    refocus(() => w.moveActiveTab(1)),
    needTab,
  );

  const noSplit = () => needTab() ?? (w.activeTab && splitReason(w.activeTab, w.focusedSpec()));
  add(
    "pane.splitRight",
    "Split pane right",
    "Project & sessions",
    ["vertical"],
    refocus(() => void shell.tabs.splitPane("row")),
    noSplit,
  );
  add(
    "pane.splitDown",
    "Split pane down",
    "Project & sessions",
    ["horizontal"],
    refocus(() => void shell.tabs.splitPane("column")),
    noSplit,
  );
  registry.register({
    id: "pane.maximize" satisfies Action,
    get label() {
      const tab = w.activeTab;
      return tab && shell.getState().maximized === tab.id ? "Restore panes" : "Maximise pane";
    },
    group: "Project & sessions",
    keywords: ["full screen", "restore panes", "maximize", "maximise pane"],
    run: () => shell.tabs.toggleMaximize(),
    available: () =>
      needTab() ??
      (w.activeTab?.root.kind === "split" ? undefined : "Split the tab into panes first"),
  });
  add(
    "pane.close",
    "Close pane",
    "Project & sessions",
    [],
    // Asks first when that ends what runs in the pane; the answer refocuses.
    () => shell.tabs.requestClosePane(),
    needTab,
  );
  for (const [id, label, side] of [
    ["pane.focusLeft", "Focus pane on the left", "left"],
    ["pane.focusRight", "Focus pane on the right", "right"],
    ["pane.focusUp", "Focus pane above", "up"],
    ["pane.focusDown", "Focus pane below", "down"],
  ] as const) {
    registry.register({
      id,
      label,
      group: "Project & sessions",
      keywords: ["move"],
      keyLeftToFields: true,
      keyPassesWhenUnavailable: true,
      available: () => {
        const tab = w.activeTab;
        if (!tab) return NO_TAB;
        return neighbor(tab.root, tab.focused, side) ? undefined : "No pane in this direction";
      },
      run: () => w.focusNeighbor(side),
    });
  }
  // Panes are arranged by swapping one with its neighbour and by turning a
  // split the other way; both need a split to act on.
  const needSplit = () =>
    needTab() ??
    (w.activeTab?.root.kind === "split" ? undefined : "Split the tab into panes first");
  for (const [id, label, side] of [
    ["pane.moveLeft", "Move pane left", "left"],
    ["pane.moveRight", "Move pane right", "right"],
    ["pane.moveUp", "Move pane up", "up"],
    ["pane.moveDown", "Move pane down", "down"],
  ] as const) {
    add(
      id,
      label,
      "Project & sessions",
      ["swap", "arrange", "reorder"],
      () => w.movePane(side),
      needSplit,
    );
  }
  add(
    "pane.flipLayout",
    "Change split layout",
    "Project & sessions",
    ["rotate", "flip", "side by side", "stacked", "arrange"],
    () => w.flipLayout(),
    needSplit,
  );
  add(
    "pane.nextLayout",
    "Split or change layout",
    "Project & sessions",
    ["split", "layout", "columns", "rows", "side by side", "grid", "next"],
    () => void shell.tabs.nextLayout(),
    noSplit,
  );
  add(
    "pane.equalize",
    "Equalize pane sizes",
    "Project & sessions",
    ["even", "balance", "reset sizes", "layout"],
    () => shell.tabs.equalize(),
    needSplit,
  );
  // Each choice of the layout menu, by name, for the palette.
  for (const { id, label } of LAYOUT_CHOICES) {
    registry.register({
      id: `pane.layout.${id}`,
      label: `Pane layout: ${label}`,
      group: "Project & sessions",
      keywords: ["layout", "arrange", label.toLowerCase()],
      run: () => shell.tabs.setLayout(id),
      available: () => {
        const tab = w.activeTab;
        if (!tab) return NO_TAB;
        if (splitReason(tab, w.focusedSpec())) return splitReason(tab, w.focusedSpec());
        return layoutReason(id, paneIds(tab.root).length);
      },
    });
  }

  // In a text field outside the terminal, such as the find bar's, these keys
  // are the field's: copy and paste its text, and never wipe the scrollback.
  for (const [id, label, keywords, run] of [
    ["terminal.copy", "Copy selection", ["clipboard"], () => shell.terminalTools.copySelection()],
    ["terminal.paste", "Paste", ["clipboard"], () => shell.terminalTools.pasteClipboard()],
    [
      "terminal.clear",
      "Clear scrollback",
      ["reset"],
      () => shell.activeController()?.terminal.clear(),
    ],
  ] as const) {
    registry.register({
      id,
      label,
      group: "Terminal & agents",
      keywords,
      run,
      available: needTerminal,
      keyLeftToFields: true,
    });
  }
  const NO_COMMANDS = "This pane has no finished command to move to";
  for (const [id, label, step] of [
    ["terminal.previousCommand", "Go to previous command", -1],
    ["terminal.nextCommand", "Go to next command", 1],
  ] as const) {
    registry.register({
      id,
      label,
      group: "Terminal & agents",
      keywords: ["jump", "scroll", "block", "mark"],
      keyPassesWhenUnavailable: true,
      keyLeftToFields: true,
      available: () => (shell.activeController()?.canJump ? undefined : NO_COMMANDS),
      run: () => {
        shell.activeController()?.jumpToCommand(step);
      },
    });
  }
  for (const [id, label, part] of [
    ["terminal.copyCommand", "Copy command", "command"],
    ["terminal.copyOutput", "Copy command output", "output"],
  ] as const) {
    registry.register({
      id,
      label,
      group: "Terminal & agents",
      keywords: ["block", "clipboard", "last", "result"],
      available: () => {
        const block = shell.activeController()?.copyTarget;
        if (!block) return "This pane has no finished command";
        return part === "output" && !block.hasOutput ? "That command printed nothing" : undefined;
      },
      run: async () => {
        const controller = shell.activeController();
        const block = controller?.copyTarget;
        if (controller && block) await controller.copyBlock(block.id, part);
      },
    });
  }
  add(
    "terminal.find",
    "Find in terminal",
    "Terminal & agents",
    ["search", "find", "match"],
    () => shell.activeController()?.openFind(),
    // Not into a pane out of sight under the editor.
    () => (shell.workAreaCovered() ? COVERED : needTerminal()),
  );
  registry.register({
    id: "terminal.openOutput",
    label: "Open command output",
    group: "Terminal & agents",
    keywords: ["block", "full", "output", "log", "scrollback", "result"],
    available: () =>
      shell.activeController()?.outputTarget ? undefined : "No command here kept its full output",
    run: () => {
      shell.terminalTools.openLastOutput();
    },
  });
  for (const [id, label, step] of [
    ["terminal.zoomIn", "Zoom in", 1],
    ["terminal.zoomOut", "Zoom out", -1],
    ["terminal.zoomReset", "Reset application zoom", 0],
  ] as const) {
    registry.register({
      id,
      label,
      group: "Settings",
      keywords: ["zoom", "scale", "bigger", "smaller"],
      keyLeftToFields: true,
      run: () =>
        void shell.settings
          .zoomApplication(step)
          .catch((error: unknown) => shell.hosts.notify(`Zoom not saved: ${messageOf(error)}`)),
    });
  }
  add(
    "terminal.fillPassword",
    "Type this host's password at its prompt",
    "Terminal & agents",
    ["secret", "login"],
    () => shell.hostActions.fillPassword(),
    needTerminal,
  );
  add(
    "terminal.complete",
    "Complete the command being typed",
    "Terminal & agents",
    ["suggest", "autocomplete"],
    () => void shell.activeController()?.complete(),
    needTerminal,
  );
  add(
    "broadcast.toggle",
    "Broadcast input: add or remove this pane",
    "Terminal & agents",
    ["type together"],
    refocus(() => {
      const pane = w.activeTab?.focused;
      if (pane) shell.terminalInput.broadcast.toggle(pane);
    }),
    needTab,
  );
  add(
    "broadcast.tab",
    "Broadcast input to every pane in this tab",
    "Terminal & agents",
    ["type together"],
    refocus(() => {
      const tab = w.activeTab;
      if (tab) shell.terminalInput.broadcast.set(paneIds(tab.root));
    }),
    needTab,
  );
  add(
    "broadcast.off",
    "Stop broadcasting input",
    "Terminal & agents",
    ["type together"],
    refocus(() => shell.terminalInput.broadcast.clear()),
  );
  add(
    "recording.toggle",
    () => (shell.activeController()?.getRecording() ? "Stop recording" : "Start recording"),
    "Terminal & agents",
    ["capture"],
    () => shell.terminalTools.toggleRecording(),
    () => missing(shell.recordings, "Recording") ?? needTerminal(),
  );
  const noControl = () =>
    missing(shell.runtime, "tmux") ??
    (shell.tabs.focusedRuntime()?.kind === "control"
      ? undefined
      : "The focused pane is not a tmux session in control mode");
  const noRuntime = () =>
    missing(shell.runtime, "tmux") ??
    (shell.tabs.focusedRuntime() === undefined
      ? "The focused pane is not a tmux session"
      : undefined);
  const runtimeCall =
    (call: (client: RuntimeClient, control: number) => Promise<unknown>) => () => {
      const focused = shell.tabs.focusedRuntime();
      if (focused?.kind !== "control" || !shell.runtime) return;
      call(shell.runtime, focused.control).catch((error: unknown) =>
        shell.hosts.notify(`tmux: ${messageOf(error)}`),
      );
    };
  add(
    "tmux.newWindow",
    "New tmux window",
    "Terminal & agents",
    [],
    runtimeCall((client, control) => client.newWindow(control)),
    noControl,
  );
  add(
    "tmux.detach",
    "Detach from tmux, leaving its windows running",
    "Terminal & agents",
    [],
    () => {
      const focused = shell.tabs.focusedRuntime();
      if (focused?.kind === "pty") {
        // tmux's own client ends with its terminal, and the session goes on.
        const tab = shell.workspace.activeTab;
        if (tab) shell.workspace.closeTab(tab.id);
      } else {
        shell.tabs.detachRuntime();
      }
    },
    () => (shell.tabs.focusedDetached() ? "This tab is detached already" : noRuntime()),
  );
  add(
    "tmux.fullView",
    "Open full tmux view, with all the panes of a split window",
    "Terminal & agents",
    ["split", "panes"],
    () => shell.tabs.openFullTmuxView(),
    noControl,
  );
  add(
    "tmux.attachAgain",
    "Attach this tmux session again",
    "Terminal & agents",
    ["reattach"],
    () => shell.tabs.attachRuntimeAgain(),
    () => (shell.tabs.focusedDetached() ? undefined : "This tab is not detached"),
  );

  // ~/.ssh/config opens Add host on its list, where the hosts are chosen.
  add("hosts.import", "Import hosts from ~/.ssh/config", "Host tools", ["import", "migrate"], () =>
    shell.hostActions.addHost("sshConfig"),
  );
  for (const [id, label] of [
    ["hosts.importCsv", "Import hosts from a file or cloud\u2026"],
    ["hosts.importMobaXterm", "Import hosts from MobaXterm"],
    ["hosts.importPutty", "Import hosts from PuTTY on this computer"],
  ] as const) {
    add(
      id,
      label,
      "Host tools",
      [
        "import",
        "migrate",
        "Import hosts from a CSV file",
        "Import hosts from MobaXterm",
        "Import hosts from PuTTY on this computer",
      ],
      () => {
        shell.windowLayout.showTree();
        shell.hostActions.addHost("fileOrCloud");
      },
    );
  }
  for (const [id, label] of [
    ["hosts.importPuttyExport", "Import hosts from a PuTTY .reg export"],
    ["hosts.importSecureCrt", "Import hosts from SecureCRT"],
  ] as const) {
    add(id, label, "Host tools", ["import", "migrate"], () => {
      shell.windowLayout.showTree();
      return shell.hosts.importFrom(IMPORTS[id]).then(
        () => undefined,
        (error: unknown) => shell.hosts.notify(`Import failed: ${messageOf(error)}`),
      );
    });
  }

  add(
    "hosts.add",
    "Add host",
    "Host tools",
    ["new host", "connect", "ssh", "server", "remote"],
    () => shell.hostActions.addHost(),
  );
  add("vault.open", "Open the vault", "Host tools", ["keys", "passwords", "identities"], () =>
    shell.hostActions.openVault(),
  );
  add("vault.lock", "Lock the vault", "Host tools", ["keys", "passwords"], () => {
    shell.vault.lock().catch((error: unknown) => console.warn("lock failed", error));
  });
  add(
    "sync.open",
    "Sync hosts, projects and settings with other devices",
    "Settings",
    ["devices", "snippets"],
    () => shell.settings.open({ group: "security" }),
    () => missing(shell.sync && shell.settings.available, "Sync"),
  );
  add(
    "history.open",
    "Search the command history",
    "Host tools",
    ["commands", "past"],
    () => shell.hostActions.openTerminalTools("History"),
    () => missing(shell.terminalTools.history, "History"),
  );
  add(
    "forwards.open",
    "Port forwarding",
    "Host tools",
    ["tunnel", "ssh -L"],
    () =>
      shell.hostActions.openHostTools(
        shell.hostActions.focusedHost()?.id ?? null,
        false,
        "Tunnels",
      ),
    () => missing(shell.forwards, "Port forwarding"),
  );
  add(
    "snippets.open",
    "Snippets",
    "Host tools",
    ["saved commands"],
    () =>
      shell.hostActions.openHostTools(
        shell.hostActions.focusedHost()?.id ?? null,
        false,
        "Terminal tools",
      ),
    () => missing(shell.snippets, "Snippets"),
  );
  add(
    "serial.open",
    "Open a serial port",
    "Host tools",
    ["com", "tty"],
    () => shell.serialPicker.setOpen(true),
    () => missing(shell.serial, "Serial"),
  );
  add(
    "recordings.open",
    "Recordings: play back recorded sessions",
    "Host tools",
    ["replay"],
    () => shell.hostActions.openTerminalTools("Session logs"),
    () => missing(shell.recordings, "Recordings"),
  );
  add(
    "triggers.open",
    "Highlight sets and triggers",
    "Settings",
    ["highlight", "rules"],
    () => shell.settings.open({ group: "notifications" }),
    () =>
      missing(shell.triggers, "Highlight sets") ??
      (shell.settings.available ? undefined : "Settings are not available in this window"),
  );
  add(
    "captures.open",
    "Captured lines: what trigger rules kept",
    "Terminal & agents",
    ["triggers"],
    () => shell.terminalTools.openCaptures(),
  );
  add(
    "files.open",
    "Files on this host (SFTP)",
    "Host tools",
    ["sftp", "upload", "download"],
    () => {
      const host = shell.hostActions.focusedHost();
      if (host) shell.hostActions.openFiles(host);
    },
    () => {
      if (!shell.files) return "Files are not available in this window";
      if (w.focusedSpec()?.kind === "telnet") return "Telnet carries no files";
      return shell.hostActions.focusedHost()
        ? undefined
        : "Open files from a saved host: its files button in the sidebar";
    },
  );
  add(
    "updates.check",
    "Check for updates",
    "Settings",
    ["version", "upgrade"],
    () => {
      if (shell.settings.available) shell.settings.open({ group: "updates" });
      void shell.updates?.check(true);
    },
    () => missing(shell.updates, "Updates"),
  );
  add(
    "updates.auto",
    () =>
      shell.updates?.getSnapshot().auto
        ? "Stop checking for updates at startup"
        : "Check for updates at startup",
    "Settings",
    ["version", "upgrade"],
    () => {
      const updates = shell.updates;
      if (!updates) return;
      const auto = !updates.getSnapshot().auto;
      updates.setAuto(auto);
      shell.hosts.notify(
        auto
          ? "Tauminus looks for a new version when it starts, once a day."
          : "Tauminus no longer looks for a new version when it starts.",
      );
    },
    () => missing(shell.updates, "Updates"),
  );
}

/** A field that edits text, other than the terminal's own input. */
function isTextField(target: EventTarget | null | undefined): boolean {
  if (!(target instanceof HTMLElement) || target.closest(".xterm")) return false;
  return (
    target instanceof HTMLTextAreaElement ||
    (target instanceof HTMLInputElement &&
      !["button", "checkbox", "radio"].includes(target.type)) ||
    target.isContentEditable
  );
}
