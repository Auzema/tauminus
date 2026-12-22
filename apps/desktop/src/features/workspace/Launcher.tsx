// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The New tab launcher (spec 7.2): a menu anchored under the New tab button,
// not a second command palette. Its head says where a new tab opens, the
// host and the folder. Its groups are Terminal, Coding agents, and Preview & settings.
// There is no Open file and no Open diff (7.2-R7).
// Unavailable rows stay, and Up, Down, Home and End stop on them so their
// reasons are read (24-R4).

import { parseAgentArguments } from "@/ipc/agent-arguments.ts";
import { HOME_PROJECT } from "./workspace.ts";
import { tauriLinks } from "@/ipc/links.ts";
import { useEffect, useState, useSyncExternalStore } from "react";

import { type Workbench } from "@/app/workbench.ts";
import { type LaunchPlace, type TabLauncher } from "@/app/window-state.ts";
import { sessionHost } from "@/features/workspace/session-place.ts";
import {
  AgentMark,
  ChevronDown,
  ChevronRight,
  Folder,
  Preferences,
  TerminalMark,
  WebPage,
} from "@/design/icons.tsx";
import { Spinner } from "@/design/Button.tsx";
import { AgentIcon, ShellIcon } from "@/design/BrandMark.tsx";
import { uniqueKeys } from "@/design/cx.ts";
import { Menu, type MenuEntry, type MenuItem } from "@/design/Menu.tsx";
import type { InventoryView, LocalShellView } from "@/ipc/index.ts";

/** Why the Coding agents rows wait: agents start from New tab with M5-07 (#154). */
export const NO_AGENTS = "Agent inventory has not been checked";
/** Why Host settings waits in a window without the settings store. */
const NO_SETTINGS = "Settings are not available in this window";

/** What the launcher's rows do. */
interface LaunchActions {
  preview: MenuItem;
  worktree: MenuItem;
  /** Opens a terminal tab with the shell at `path`, or the default shell for `undefined`. */
  openShell(path: string | undefined): void;
  /** Opens Settings on the Terminal group for the place's host. */
  openHostSettings(): void;
  /** Whether Settings can open in this window. */
  readonly settings: boolean;
}

/**
 * The launcher's rows for `place`. This computer lists `shells` with the
 * default marked; a saved host lists its login shell until the inventory
 * lists its shells (M3-04). When nothing can open at the place, its
 * terminal rows say why. O(s) for s shells.
 */
function launcherEntries(
  place: LaunchPlace,
  shells: readonly LocalShellView[],
  actions: LaunchActions,
  agents?: MenuEntry[],
): MenuEntry[] {
  const why = place.unavailable;
  const runs = (run: () => void) => (why === undefined ? { run } : { reason: why });
  const terminals: MenuEntry[] =
    place.hostId === null && shells.length > 0
      ? shells.map((shell) => ({
          label: shell.name,
          icon: <ShellIcon name={shell.path} />,
          ...(shell.default ? { hint: "default" } : {}),
          // The default starts as a tab with no pick would, with its login.
          ...runs(() => actions.openShell(shell.default ? undefined : shell.path)),
        }))
      : [
          {
            label: place.hostId === null ? "Default shell" : "Login shell",
            icon: <TerminalMark />,
            hint: "default",
            ...runs(() => actions.openShell(undefined)),
          },
        ];
  // Settings open whatever the host's state; a host no longer saved falls
  // back to App scope there, and the dialog says so.
  const settings = actions.settings
    ? { run: () => actions.openHostSettings() }
    : { reason: NO_SETTINGS };
  return [
    { heading: "Terminal" },
    ...terminals,
    { heading: "Coding agents" },
    ...(agents ?? [{ label: "Coding agent", icon: <AgentMark />, reason: NO_AGENTS }]),
    actions.worktree,
    { heading: "Preview & settings" },
    actions.preview,
    { label: "Host settings", icon: <Preferences />, hint: place.host, ...settings },
  ];
}

const agentTools = [
  ["claude", "Claude Code", "https://code.claude.com/docs/en/setup"],
  ["codex", "Codex", "https://developers.openai.com/codex/cli/"],
  ["opencode", "OpenCode", "https://opencode.ai/docs/"],
  ["gemini", "Gemini CLI", "https://geminicli.com/docs/get-started/installation/"],
] as const;

function cliId(group: string): string {
  return group === "claude" ? "claude-code" : group === "gemini" ? "gemini-cli" : group;
}

/** `codex` from `/usr/bin/codex` or `C:\\Tools\\codex.exe`. */
export function commandName(path: string): string {
  return (path.split(/[\\/]/u).pop() ?? path).replace(/\.(exe|cmd|bat|ps1)$/iu, "");
}

/** Whether an inventory has looked for any agent CLI yet. */
function checkedAgents(inventory: InventoryView): boolean {
  return agentTools.some(([group]) => inventory.probes.some((probe) => probe.group === group));
}

export function agentRows(
  inventory: InventoryView,
  expanded: boolean,
  toggle: () => void,
  setup: (url: string) => void,
  unavailable?: (group: string) => string | undefined,
  launch?: (group: string) => void,
): MenuItem[] {
  const installed: MenuItem[] = [];
  const missing: MenuItem[] = [];
  for (const [group, label, url] of agentTools) {
    const probe = inventory.probes.find((p) => p.group === group);
    if (probe?.status === "notFound") {
      missing.push(
        { label, reason: "Not installed" },
        { label: "Setup " + label, run: () => setup(url) },
      );
    } else {
      const reason = unavailable?.(group);
      installed.push({
        label,
        icon: <AgentIcon agent={label} fallback={<AgentMark />} />,
        // The command's name, as the reference shows it; the folder adds nothing here.
        ...(probe?.data[0] ? { hint: commandName(probe.data[0].path) } : {}),
        ...(launch && !reason && probe?.status === "found" && probe.data.length
          ? { run: () => launch(group) }
          : {
              reason:
                reason ??
                (probe?.data.length ? "Agent launch is unavailable" : (probe?.reason ?? NO_AGENTS)),
            }),
      });
    }
  }
  return [
    ...installed,
    ...(missing.length
      ? [
          {
            label: missing.length / 2 + " more agents not installed",
            icon: expanded ? <ChevronDown /> : <ChevronRight />,
            expanded,
            run: toggle,
          },
          ...(expanded ? missing : []),
        ]
      : []),
  ];
}

/** The same launcher opens under the tab strip button or a project row's opener. */
// Each reviewed picker can submit one choice, even if two activation events overlap.
const submittedTaskLaunches = new WeakSet<TabLauncher>();

export function Launcher({
  shell,
  launcher,
  screen = false,
}: {
  shell: Workbench;
  launcher: TabLauncher;
  screen?: boolean;
}) {
  const { at, target, menuId, taskCheckout } = launcher;
  useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const { workspace } = shell;
  useSyncExternalStore(workspace.subscribe, workspace.getSnapshot);
  const place = shell.tabs.launchPlace(target);
  const { hostId } = place;
  const windowsProject = hostId !== null && place.path !== undefined && !place.path.startsWith("/");
  const subscribe = (listener: () => void) => {
    const stops: (() => void)[] = [];
    if (hostId !== null) {
      workspace.forEachTerminal((terminal) => {
        if (sessionHost(terminal.spec)?.id === hostId) stops.push(terminal.subscribe(listener));
      });
    }
    return () => stops.forEach((stop) => stop());
  };
  useSyncExternalStore(subscribe, () =>
    hostId === null ? undefined : shell.hostActions.disconnectedReason(hostId),
  );

  const [expanded, setExpanded] = useState(false);
  const [preferences, setPreferences] = useState<{
    host: string | null;
    executable?: string | undefined;
  }>();
  useEffect(() => {
    let active = true;
    void shell.settings.client?.list(hostId ?? undefined).then(
      (rows) => {
        if (active)
          setPreferences({
            host: hostId,
            executable: rows.find((row) => row.id === "agents.customExecutable")?.value.text,
          });
      },
      () => {
        if (active) setPreferences(undefined);
      },
    );
    return () => {
      active = false;
    };
  }, [shell, hostId]);
  const customExecutable = preferences?.host === hostId ? preferences.executable : undefined;
  const [inventory, setInventory] = useState<{
    host: string | null;
    value: InventoryView | null;
  }>();
  useEffect(() => {
    let active = true;
    const preflight = shell.preflight;
    void preflight
      ?.get(hostId)
      // This computer is checked on the first New tab, so its agents list at
      // once; a saved host is checked only when the user asks (it signs in).
      .then((value) => (hostId === null && !checkedAgents(value) ? preflight.run(null) : value))
      .then(
        (value) => {
          if (active) setInventory({ host: hostId, value });
        },
        () => {
          if (active) setInventory({ host: hostId, value: null });
        },
      );
    return () => {
      active = false;
    };
  }, [shell, hostId]);
  const [shells, setShells] = useState<LocalShellView[]>([]);
  useEffect(() => {
    if (hostId !== null) return undefined;
    let current = true;
    void shell.hostActions.localShells().then((found) => {
      if (current) setShells(found);
    });
    return () => {
      current = false;
    };
  }, [hostId, shell]);

  const currentInventory = inventory?.host === hostId ? inventory.value : undefined;
  const pendingAgent: MenuItem =
    currentInventory === null
      ? {
          label: "Coding agent",
          icon: <AgentMark />,
          hint: hostId === null ? "Check failed" : "Load failed",
          reason:
            hostId === null
              ? "Check failed. Rescan in Settings > Agents & sessions."
              : "Could not load saved agent inventory. Rescan in Settings > Agents & sessions.",
        }
      : shell.preflight
        ? {
            label: "Coding agent",
            icon: <Spinner />,
            hint: hostId === null ? "Checking..." : "Loading...",
            reason:
              hostId === null
                ? "Checking for installed agent CLIs"
                : "Loading saved agent inventory",
          }
        : { label: "Coding agent", icon: <AgentMark />, reason: NO_AGENTS };
  const projectId = target.kind === "project" ? target.project.id : null;
  const launch = async (group: string) => {
    const current = shell.tabs.launchPlace(target);
    if (current.hostId !== hostId || current.unavailable) return;
    if (taskCheckout && current.path !== taskCheckout.projectPath) {
      shell.hosts.notify("The selected project changed. Reopen Task worktrees.");
      return;
    }
    if (taskCheckout) {
      if (submittedTaskLaunches.has(launcher)) return;
      submittedTaskLaunches.add(launcher);
    }
    try {
      const settings = await shell.settings.client?.list(hostId ?? undefined);
      const saved = settings?.find((item) => item.id === `agents.${group}Args`)?.value;
      const args = parseAgentArguments(saved && "text" in saved ? saved.text : "");
      if (!args) throw new Error("Check the agent's launch arguments in Settings.");
      const placeNow = shell.tabs.launchPlace(target);
      if (placeNow.hostId !== hostId || placeNow.path !== current.path || placeNow.unavailable)
        throw new Error("The launch target changed before the agent could start.");
      const executable =
        group === "custom"
          ? settings?.find((row) => row.id === "agents.customExecutable")?.value.text
          : null;
      if (group === "custom" && (!executable || executable !== customExecutable)) {
        throw new Error("The custom command changed. Reopen New tab to review it.");
      }
      const request = {
        hostId,
        projectId,
        folder: taskCheckout?.path ?? current.path ?? null,
        ...(taskCheckout && { taskCheckout }),
        cli: cliId(group),
        executable: executable ?? null,
        args,
      };
      shell.tabs.openPlainAgent(
        request,
        group === "custom"
          ? "Custom command"
          : (agentTools.find(([id]) => id === group)?.[1] ?? group),
        current.host,
      );
    } catch (error) {
      shell.hosts.notify(error instanceof Error ? error.message : String(error));
    }
  };
  const worktreeReason = shell.tabs.launcherWorktreeReason(launcher);
  const actions = {
    worktree: {
      label: "Create task worktree…",
      icon: <Folder />,
      ...(worktreeReason
        ? { reason: worktreeReason }
        : { run: () => shell.tabs.openLauncherWorktree(launcher) }),
    },
    preview: {
      label: "Web preview",
      icon: <WebPage />,
      ...(target.kind === "project" && { hint: target.project.name }),
      ...(target.kind === "host"
        ? { reason: "Select a project to open a web preview." }
        : {
            run: () =>
              shell.tabs.openPreview(
                target.kind === "project" ? target.project : { id: HOME_PROJECT, host: null },
              ),
          }),
    },
    openShell: (path: string | undefined) => void shell.tabs.openLauncherShell(target, path),
    openHostSettings: () => shell.hostActions.openHostSettings(hostId),
    settings: shell.settings.available,
  };
  const agents: MenuEntry[] = [
    ...(currentInventory
      ? agentRows(
          currentInventory,
          expanded,
          () => setExpanded(!expanded),
          (url) => {
            void tauriLinks.open(url).catch((error) => shell.hosts.notify(String(error)));
          },
          () => place.unavailable,
          (group) => void launch(group),
        )
      : [pendingAgent]),
    ...(customExecutable
      ? [
          {
            label: "Custom command",
            hint: customExecutable,
            icon: <AgentMark />,
            ...(place.unavailable
              ? { reason: place.unavailable }
              : { run: () => void launch("custom") }),
          },
        ]
      : []),
  ];
  const items = taskCheckout ? agents : launcherEntries(place, shells, actions, agents);
  const showLocation = screen || taskCheckout || target.kind !== "project";
  const locationSummary = (
    <>
      <strong>{place.host}</strong>
      <span>{taskCheckout?.path ?? place.path ?? "No project"}</span>
    </>
  );
  const head =
    showLocation || windowsProject ? (
      <>
        {showLocation && locationSummary}
        {windowsProject && <span>Terminals start in the host's default folder</span>}
      </>
    ) : null;
  if (screen) {
    const keys = uniqueKeys(
      items.map((item) =>
        item === "sep" ? "separator" : "heading" in item ? item.heading : item.label,
      ),
    );
    return (
      <section className="tm-phone-launch" aria-label={`New tab on ${place.host}`}>
        <div className="grid gap-1">{head}</div>
        {items.map((item, index) =>
          item === "sep" ? (
            <hr key={keys[index]} />
          ) : "heading" in item ? (
            <h2 key={keys[index]}>{item.heading}</h2>
          ) : (
            <button
              key={keys[index]}
              type="button"
              disabled={!item.run}
              aria-expanded={item.expanded}
              aria-describedby={item.descriptionId}
              onClick={() => {
                if (item.expanded === undefined) shell.tabs.closeTabLauncher(false);
                item.run?.();
              }}
            >
              {item.icon}
              <span>{item.label}</span>
              {(item.reason || item.hint) && <small>{item.reason ?? item.hint}</small>}
            </button>
          ),
        )}
      </section>
    );
  }
  return (
    <Menu
      {...(menuId === undefined ? {} : { id: menuId })}
      x={at.x}
      y={at.y}
      opener={at.opener}
      label={`New tab on ${place.host}`}
      head={head}
      description={showLocation ? undefined : locationSummary}
      items={items}
      focusDisabled
      refocusOnOutside
      onClose={(refocus) => shell.tabs.closeTabLauncher(refocus)}
    />
  );
}
