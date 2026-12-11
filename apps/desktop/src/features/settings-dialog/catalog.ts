// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { parseAgentArguments } from "@/ipc/agent-arguments.ts";

/** The twelve groups of spec 22.1-R3, in their fixed order. */
export const GROUPS = [
  { id: "appearance", label: "Appearance", fills: null },
  { id: "workspace", label: "Workspace & navigation", fills: null },
  { id: "terminal", label: "Terminal", fills: "M3 Hosts and connections" },
  { id: "connections", label: "Connections & hosts", fills: "M3 Hosts and connections" },
  { id: "agents", label: "Agents & sessions", fills: "M5 Agents and the Agents list" },
  { id: "files", label: "Files & transfers", fills: "M7 Files, editor and Git" },
  { id: "notifications", label: "Notifications", fills: "M5 Agents and the Agents list" },
  { id: "shortcuts", label: "Keyboard shortcuts", fills: null },
  { id: "security", label: "Security, vault & sync", fills: "M9 Host tools, Settings and updates" },
  { id: "history", label: "History & recordings", fills: null },
  { id: "updates", label: "Updates & dependencies", fills: "M9 Host tools, Settings and updates" },
  { id: "about", label: "About & diagnostics", fills: "M9 Host tools, Settings and updates" },
] as const;

export type GroupId = (typeof GROUPS)[number]["id"];

/** What the dialog shows about one setting. The store owns the value, the kind and the flags. */
export interface Entry {
  /** The store's setting id. */
  readonly id: string;
  readonly group: GroupId;
  readonly label: string;
  readonly description: string;
  /** Extra words the search matches besides the label, description and group. */
  readonly keywords?: string;
  /** Display text of a choice, by value. A value without one shows as is. */
  readonly optionLabels?: Readonly<Record<string, string>>;
  /** Choices that cannot be picked yet, by value, with the reason. */
  readonly unavailableOptions?: Readonly<Record<string, string>>;
  /** The control shows a font family: a missing one shows its fallback. */
  readonly font?: boolean;
  /** The family a missing font falls back to, when it is not the interface fallback. */
  readonly fontFallback?: string;
  readonly unit?: string;
  readonly validateText?: (text: string) => string | undefined;
}

export const NO_TRAY_CLOSE_REASON =
  "No system tray is available on this desktop. Close falls back to minimizing the window.";
const NO_TRAY_MINIMIZE_REASON =
  "No system tray is available on this desktop. Minimize goes to the taskbar.";

/** Annotates tray-dependent settings when the OS desktop provides no system tray. */
export function catalogForTray(
  entries: readonly Entry[],
  trayAvailable: boolean,
): readonly Entry[] {
  if (trayAvailable) return entries;
  return entries.map((entry) => {
    if (entry.id === "workspace.closeButton") {
      return {
        ...entry,
        description: `${entry.description} ${NO_TRAY_CLOSE_REASON}`,
        unavailableOptions: { ...entry.unavailableOptions, tray: NO_TRAY_CLOSE_REASON },
      };
    }
    if (entry.id === "workspace.minimizeButton") {
      return {
        ...entry,
        description: `${entry.description} ${NO_TRAY_MINIMIZE_REASON}`,
        unavailableOptions: { ...entry.unavailableOptions, tray: NO_TRAY_MINIMIZE_REASON },
      };
    }
    return entry;
  });
}

/** The settings this build shows. A group without entries names the milestone that fills it. */
export const CATALOG: readonly Entry[] = [
  {
    id: "notify.input",
    group: "notifications",
    label: "Needs input",
    description: "An agent asks a question or requests permission.",
  },
  {
    id: "notify.completed",
    group: "notifications",
    label: "Completed",
    description: "An agent finishes a task.",
  },
  {
    id: "notify.failed",
    group: "notifications",
    label: "Failed",
    description: "An agent reports a confirmed failure.",
  },
  {
    id: "notify.interrupted",
    group: "notifications",
    label: "Interrupted",
    description: "An agent stops unexpectedly during a task.",
  },
  {
    id: "notify.transfer",
    group: "notifications",
    label: "Transfers",
    description: "A file transfer finishes or fails.",
  },
  {
    id: "notify.connection",
    group: "notifications",
    label: "Connection",
    description: "A host disconnects or reconnects.",
  },
  {
    id: "notify.install",
    group: "notifications",
    label: "Runtime installs",
    description: "A runtime installation finishes or fails.",
  },
  {
    id: "notify.sound",
    group: "notifications",
    label: "Sound",
    description: "Play a short sound with notifications.",
  },
  {
    id: "notify.os",
    group: "notifications",
    label: "OS notifications",
    description: "Show notifications in the system notification centre.",
  },
  {
    id: "notify.quiet",
    group: "notifications",
    label: "Quiet mode",
    description: "Silence notifications while activity counts continue to update.",
  },
  {
    id: "notify.mute",
    group: "notifications",
    label: "Mute this host",
    description: "Silence notifications for the selected host.",
  },
  {
    id: "agents.defaultRuntime",
    group: "agents",
    label: "SSH agent session runtime",
    description:
      "Choose how new agents run on saved SSH hosts. A tmux session can be reattached after disconnecting.",
    keywords: "default runtime plain PTY tmux foreground terminal persistent",
    optionLabels: { plain: "Foreground terminal (Plain PTY)", tmux: "Persistent session (tmux)" },
  },
  {
    id: "agents.customExecutable",
    group: "agents",
    label: "Custom command",
    description: "Full path to the executable on this host.",
  },
  ...Object.entries({
    custom: "Custom command",
    claude: "Claude Code",
    codex: "Codex",
    opencode: "OpenCode",
    gemini: "Gemini CLI",
  }).map(([cli, name]): Entry => ({
    id: `agents.${cli}Args`,
    group: "agents",
    label: `${name} launch arguments`,
    validateText: (text) =>
      parseAgentArguments(text)
        ? undefined
        : "Enter a JSON array with up to 64 string arguments and 8192 bytes of text.",
    description:
      'Enter a JSON array such as ["--model", "my model"]. Each entry is passed as one argument at the next launch.',
  })),
  {
    id: "appearance.theme",
    group: "appearance",
    label: "Theme",
    description: "System follows the OS setting and changes with it.",
    keywords: "dark light mode colour color",
    optionLabels: { system: "System", dark: "Dark", light: "Light" },
  },
  {
    id: "appearance.uiFont",
    group: "appearance",
    label: "Interface font",
    description: "Used for menus, labels and dialogs. Separate from the terminal font.",
    keywords: "typeface",
    font: true,
  },
  {
    id: "appearance.uiSize",
    group: "appearance",
    label: "Interface text size",
    description: "Scales interface text. Terminal size is set under Terminal.",
    keywords: "font size zoom",
    optionLabels: { small: "Small", default: "Default", large: "Large" },
  },
  {
    id: "appearance.density",
    group: "appearance",
    label: "Density",
    description: "Row and control height in lists, tabs and menus.",
    keywords: "spacing compact",
    optionLabels: { compact: "Compact", default: "Default", comfortable: "Comfortable" },
  },
  {
    id: "appearance.motion",
    group: "appearance",
    label: "Reduced motion",
    description: "System follows the OS accessibility setting.",
    keywords: "animation accessibility",
    optionLabels: { system: "System", reduce: "Reduce", full: "Full motion" },
  },
  {
    id: "appearance.avatars",
    group: "appearance",
    label: "Show repository avatars",
    description: "Fetches project owners' avatars from GitHub.",
    keywords: "github avatar owner organisation organization logo privacy",
  },
  {
    id: "workspace.onLaunch",
    group: "workspace",
    label: "On launch",
    description: "What opens when Tauminus starts on this device.",
    keywords: "restore startup",
    optionLabels: { restore: "Restore last workspace", terminal: "New local terminal" },
  },
  {
    id: "workspace.railLabels",
    group: "workspace",
    label: "Names under rail icons",
    description: "Short names under each host icon in the collapsed sidebar.",
    keywords: "rail sidebar collapsed labels",
  },
  {
    id: "workspace.agentsRegion",
    group: "workspace",
    label: "Agents region in the sidebar",
    description: "The agent list below Hosts.",
    keywords: "agents sidebar",
  },
  {
    id: "workspace.closeButton",
    group: "workspace",
    label: "Close button",
    description: "Close to tray keeps sessions and transfers running.",
    keywords: "tray quit window",
    optionLabels: { quit: "Quit", tray: "Close to tray" },
  },
  {
    id: "workspace.minimizeButton",
    group: "workspace",
    label: "Minimize button",
    description: "Where the window goes when it is minimized.",
    keywords: "window tray taskbar",
    optionLabels: { taskbar: "Taskbar", tray: "Tray" },
  },
  {
    id: "terminal.font",
    group: "terminal",
    label: "Terminal font",
    description: "Monospace font for terminals.",
    keywords: "monospace typeface",
    font: true,
    fontFallback: "JetBrains Mono",
  },
  {
    id: "terminal.size",
    group: "terminal",
    label: "Font size",
    description: "Terminal text size in px.",
    keywords: "zoom text",
    unit: "px",
  },
  {
    id: "terminal.lineHeight",
    group: "terminal",
    label: "Line height",
    description: "Space between terminal lines, as a multiple of the font size.",
    keywords: "spacing",
  },
  {
    id: "terminal.ligatures",
    group: "terminal",
    label: "Font ligatures",
    description: "Join => != and similar when the font supports it.",
    keywords: "arrow font",
  },
  {
    id: "terminal.scheme",
    group: "terminal",
    label: "Colour scheme",
    description: "Follow app theme matches Light or Dark.",
    keywords: "color palette ansi contrast",
    optionLabels: { follow: "Follow app theme", contrast: "High contrast" },
  },
  {
    id: "terminal.cursor",
    group: "terminal",
    label: "Cursor style",
    description: "Shape of the terminal cursor.",
    optionLabels: { block: "Block", bar: "Bar", underline: "Underline" },
  },
  {
    id: "terminal.cursorBlink",
    group: "terminal",
    label: "Blinking cursor",
    description: "Off keeps the cursor steady.",
    keywords: "blink",
  },
  {
    id: "terminal.scrollback",
    group: "terminal",
    label: "Scrollback lines",
    description: "Lines kept per pane. Applies to new panes.",
    keywords: "history buffer",
    unit: "lines",
  },
  {
    id: "terminal.copyOnSelect",
    group: "terminal",
    label: "Copy on select",
    description: "Selecting text copies it to the system clipboard.",
    keywords: "clipboard",
  },
  {
    id: "terminal.paste",
    group: "terminal",
    label: "Multi-line paste",
    description: "Ask before pasting several lines. Production hosts always ask.",
    keywords: "clipboard confirm",
    optionLabels: { ask: "Ask first", always: "Paste without asking" },
  },
  {
    id: "terminal.clipboard",
    group: "terminal",
    label: "Clipboard access (OSC 52)",
    description: "Let sessions use the clipboard over OSC 52.",
    keywords: "osc 52 copy paste permission",
    optionLabels: { deny: "Deny", write: "Allow write only", both: "Allow read and write" },
  },
  {
    id: "terminal.bell",
    group: "terminal",
    label: "Bell",
    description: "What a terminal bell does. A host can override it.",
    keywords: "beep sound flash",
    optionLabels: { visual: "Mark the tab", sound: "Sound", off: "Off" },
  },
  {
    id: "terminal.historySuggestions",
    group: "terminal",
    label: "History suggestions",
    description: "Show inline suggestions from host history and snippets in bash and sh.",
    keywords: "shell command history suggestion",
  },
  {
    id: "terminal.shellIntegration",
    group: "terminal",
    label: "Shell integration",
    description: "Mark prompts and command results. Applies to new terminals.",
    keywords: "prompt osc 133 marks",
  },
  {
    id: "connections.autoReconnect",
    group: "connections",
    label: "Auto-reconnect",
    description: "Retry after a dropped connection.",
    keywords: "retry drop",
  },
  {
    id: "connections.timeout",
    group: "connections",
    label: "Connect timeout",
    description: "Seconds a connection attempt may take before it fails, from 5 to 120.",
    keywords: "seconds wait",
    unit: "s",
  },
  {
    id: "connections.keepalive",
    group: "connections",
    label: "Keepalive interval",
    description: "Seconds between keepalive probes. 0 turns them off.",
    keywords: "serveraliveinterval idle",
    unit: "s",
  },
  {
    id: "connections.jump",
    group: "connections",
    label: "Jump host",
    description: "Hosts to connect through, as ProxyJump writes them.",
    keywords: "bastion proxyjump proxy",
  },
  {
    id: "connections.identity",
    group: "connections",
    label: "Identity",
    description: "Vault identity offered to every host without one of its own.",
    keywords: "key ssh vault login",
  },
  {
    id: "vault.idleMinutes",
    group: "security",
    label: "Auto-lock vault",
    description: "Lock the vault after this many idle minutes.",
    keywords: "security idle lock vault sleep",
    unit: "minutes",
  },
  {
    id: "files.hidden",
    group: "files",
    label: "Show hidden files",
    description: "Include dotfiles and hidden folders in the project file tree.",
    keywords: "files editor transfers",
  },
  {
    id: "files.open",
    group: "files",
    label: "Open files with",
    description: "Choose one click or two to open a file in the project tree.",
    optionLabels: { single: "Single click", double: "Double click" },
    keywords: "files editor transfers",
  },
  {
    id: "files.preview",
    group: "files",
    label: "Open project files in",
    description: "Open a file in the editor or start with its read-only preview.",
    optionLabels: { editor: "Editor", preview: "Read-only preview" },
    keywords: "files editor transfers",
  },
  {
    id: "files.wrap",
    group: "files",
    label: "Editor word wrap",
    description: "Wrap long lines in the editor.",
    keywords: "files editor transfers",
  },
  {
    id: "files.tabSize",
    group: "files",
    label: "Editor indent",
    description: "Spaces per indent level, or detect them from the file.",
    optionLabels: { "2": "2 spaces", "4": "4 spaces", detect: "Detect from file" },
    keywords: "files editor transfers",
  },
  {
    id: "files.destination",
    group: "files",
    label: "Default destination folder",
    description: "Local folder shown for downloads. Empty uses your home folder.",
    keywords: "files editor transfers",
  },
  {
    id: "files.concurrent",
    group: "files",
    label: "Concurrent transfers",
    description: "Transfers that run at once on this device.",
    keywords: "queue parallel upload download sftp",
    unit: "transfers",
  },
  {
    id: "history.enabled",
    group: "history",
    label: "Record command history",
    description: "Save commands and their output on this computer.",
    keywords: "record commands history",
  },
  {
    id: "history.retentionDays",
    group: "history",
    label: "Command history retention (days)",
    description: "Days to keep commands. 0 keeps them until the limit.",
    keywords: "prune keep days retention",
  },
  {
    id: "files.historyKeep",
    group: "files",
    label: "Transfers kept in history",
    description: "Finished transfers kept in the queue.",
    keywords: "queue finished clear",
    unit: "transfers",
  },
  {
    id: "files.autoSave",
    group: "files",
    label: "Auto save",
    description:
      "Saves an edited file shortly after you stop typing. Production and guarded hosts, read-only files and failed saves save by hand.",
    keywords: "editor save automatic",
  },
];
