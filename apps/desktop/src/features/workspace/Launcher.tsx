// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The New tab launcher (spec 7.2): a menu anchored under the New tab button,
// not a second command palette. Its head says where a new tab opens, the
// host and the folder. Its groups are Terminal, Coding agents, and Preview & settings.
// There is no Open file and no Open diff (7.2-R7).
// Unavailable rows stay, and Up, Down, Home and End stop on them so their
// reasons are read (24-R4).

import type { AgentCapabilitiesView, AgentStartResultView, AgentStartView } from "@/ipc/agents.ts";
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
import { AgentIcon, ShellIcon } from "@/design/BrandMark.tsx";
import { type HelperState, helperAction } from "@/features/hosts/GuardHelper.tsx";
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
  guard: MenuEntry[] = [],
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
    ...guard,
    actions.worktree,
    { heading: "Preview & settings" },
    actions.preview,
    { label: "Host settings", icon: <Preferences />, hint: place.host, ...settings },
  ];
}

/**
 * What a guarded host's helper adds to the Coding agents group (ADR 0045):
 * the reason agents are unavailable, and the Install helper or Update helper
 * row that opens the install. A helper with no install to offer (a noexec
 * home, a Windows host) gives the reason only. `undefined` while the host is
 * not guarded or its helper is installed or not read yet: the backend still
 * refuses a start it cannot guard.
 */
export function guardEntries(
  helper: HelperState | undefined,
  open: () => void,
): { reason: string | undefined; rows: MenuItem[] } {
  if (helper?.state !== "unavailable") return { reason: undefined, rows: [] };
  const action = helperAction(helper);
  return {
    reason: helper.reason,
    rows: action?.kind === "offer" ? [{ label: action.label, hint: "Guard", run: open }] : [],
  };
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

interface UnattachedAgent {
  request: AgentStartView;
  label: string;
  start: Promise<AgentStartResultView>;
  result?: AgentStartResultView;
}

function accessDescription(result: AgentStartResultView): string {
  if (result.orchestrationActive === true) return "Worktrees and workers enabled";
  if (result.orchestrationActive === false)
    return "Worktree and worker access is inactive. Start a new run and approve access to enable it.";
  return "Worktree and worker access could not be verified. Check Session Info for this session.";
}

const unclaimedStarts = new WeakMap<Workbench, Map<string, UnattachedAgent>>();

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
    runtime?: string | undefined;
  }>();
  const [orchestrationChoice, setOrchestrationChoice] = useState<{
    launcher: TabLauncher;
    path: string | undefined;
  }>();
  useEffect(() => {
    let active = true;
    void shell.settings.client?.list(hostId ?? undefined).then(
      (rows) => {
        if (active)
          setPreferences({
            host: hostId,
            executable: rows.find((row) => row.id === "agents.customExecutable")?.value.text,
            runtime: rows.find((row) => row.id === "agents.defaultRuntime")?.value.text,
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
  const [inventory, setInventory] = useState<{ host: string | null; value: InventoryView }>();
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
        () => {},
      );
    return () => {
      active = false;
    };
  }, [shell, hostId]);
  // A guarded host's agents wait for its guard helper: its status says why,
  // and which action installs or updates it.
  const guarded =
    hostId !== null &&
    shell.hosts.getSnapshot().view.hosts.some((host) => host.id === hostId && host.guarded);
  const [helper, setHelper] = useState<{
    host: string;
    helper?: HelperState;
    readFailed?: boolean;
    capabilities?: AgentCapabilitiesView[];
  }>();
  useEffect(() => {
    if (!guarded || hostId === null) return undefined;
    let active = true;
    void shell
      .guard()
      .then((guard) => guard.helperStatus(hostId))
      .then(async ({ helper: status }) => {
        if (!active) return;
        setHelper({ host: hostId, helper: status });
        if (status.state !== "installed") return;
        // The guard helper is only available on POSIX hosts.
        const capabilities = await (await shell.agents()).capabilities("posix");
        if (active) setHelper({ host: hostId, helper: status, capabilities });
      })
      .catch(() => {
        if (active) setHelper({ host: hostId, readFailed: true });
      });
    return () => {
      active = false;
    };
  }, [shell, hostId, guarded]);
  const guard = guardEntries(guarded && helper?.host === hostId ? helper.helper : undefined, () => {
    if (hostId !== null) shell.hostActions.openGuardHelper(hostId);
  });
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

  const probes = inventory?.host === hostId ? inventory.value.probes : [];
  const found = (group: string, name: string) =>
    probes.some(
      (probe) =>
        probe.group === group &&
        probe.status === "found" &&
        probe.data.some((entry) => entry.name === name),
    );
  // Worktree and worker access starts from the project's own checkout.
  const canOrchestrate =
    !taskCheckout &&
    target.kind === "project" &&
    target.project.id !== HOME_PROJECT &&
    hostId !== null &&
    place.path?.startsWith("/") &&
    !place.unavailable &&
    shell.inventory !== undefined &&
    shell.hosts
      .getSnapshot()
      .view.hosts.some((host) => host.id === hostId && host.protocol === "ssh") &&
    (!shell.settings.client || preferences?.host === hostId) &&
    shell.tabs.agentRuntime(hostId, preferences?.runtime) === "tmux" &&
    found("os", "Linux") &&
    found("runtimes", "tmux");
  const orchestration = Boolean(
    canOrchestrate &&
    orchestrationChoice?.launcher === launcher &&
    orchestrationChoice.path === place.path,
  );

  const projectId = target.kind === "project" ? target.project.id : null;
  const retries = [...(unclaimedStarts.get(shell) ?? [])].filter(
    ([, agent]) =>
      agent.request.hostId === hostId &&
      agent.request.projectId === projectId &&
      agent.request.folder === (taskCheckout?.path ?? place.path ?? null) &&
      agent.request.taskCheckout?.identity === taskCheckout?.identity,
  );
  const attachStarted = async (identity: string, agent: UnattachedAgent) => {
    const pending = unclaimedStarts.get(shell);
    const retry = agent.result !== undefined;
    const result = agent.result ?? (await agent.start);
    const { orchestrationActive, ...key } = result;
    agent.result = result;
    const store = shell.inventory;
    const original = agent.request;
    if (!pending || pending.get(identity) !== agent) return;
    if (!original.hostId || key.hostId !== original.hostId || !store)
      throw new Error("The started agent's tmux session inventory is unavailable.");
    const startedHost = original.hostId;
    const samePlace = () => {
      const latest = shell.tabs.launchPlace(target);
      return (
        latest.hostId === startedHost &&
        (latest.path ?? null) === (original.taskCheckout?.projectPath ?? original.folder) &&
        !latest.unavailable
      );
    };
    if (!samePlace()) throw new Error("The launch target changed before the agent could attach.");
    if (
      original.orchestration &&
      orchestrationActive !== false &&
      (retry || orchestrationActive == null)
    ) {
      const active = await shell
        .agents()
        .then((client) => client.orchestrationActive(key))
        .catch(() => undefined);
      agent.result = active === undefined ? key : { ...key, orchestrationActive: active };
    }
    const notice =
      original.orchestration && agent.result.orchestrationActive !== true
        ? accessDescription(agent.result)
        : undefined;
    const retryMessage = [
      `To retry attaching this session, open New tab and choose “Retry attaching ${agent.label}”.`,
      notice,
    ]
      .filter(Boolean)
      .join(" ");
    // A scan already underway may predate the successful start.
    const joined = store.state(startedHost).scanning;
    try {
      await store.scan(startedHost);
    } catch (error) {
      throw new Error(retryMessage, { cause: error });
    }
    const state = store.state(startedHost);
    const row = state.view?.sessions.find(
      (item) => item.instance === key.instance && item.id === key.runtimeId,
    );
    const view = state.view;
    const confirmed =
      view !== undefined &&
      !view.scanning &&
      !state.scanning &&
      !state.error &&
      !view.failure &&
      state.confirmedScanMs !== undefined &&
      state.confirmedScanMs === view.scannedMs;
    // The native agent launcher starts tmux sessions. A scan can succeed
    // for another runtime while tmux itself is unconfirmed.
    const tmux = view?.runtimes.find((runtime) => runtime.kind === "tmux");
    const listed = tmux?.state === "running" || tmux?.state === "notRunning";
    if (
      !row &&
      confirmed &&
      listed &&
      (tmux.sessionListComplete ?? view.skipped === 0) &&
      !joined &&
      pending.get(identity) === agent
    ) {
      pending.delete(identity);
      throw new Error(
        "The started agent session has ended. Select the agent again to start a new session.",
      );
    }
    if (!confirmed || tmux?.state !== "running" || row?.witness == null) {
      throw new Error(retryMessage);
    }
    if (pending.get(identity) !== agent) return;
    if (!samePlace()) throw new Error("The launch target changed before the agent could attach.");
    const attached = shell.tabs.attachRuntimeSession(
      startedHost,
      { instance: key.instance, runtimeId: key.runtimeId },
      row.witness,
      { host: startedHost, project: original.projectId ?? HOME_PROJECT, kind: "agent" },
    );
    if (!attached.ok) throw new Error(`${attached.reason}. ${retryMessage}`);
    if (original.taskCheckout)
      shell.runtimeTabs.rememberTaskCheckout(startedHost, key, row.witness, original.taskCheckout);
    pending.delete(identity);
    if (notice) shell.toast(`Opened ${agent.label} session ${key.runtimeId}. ${notice}`);
  };

  const launch = async (group: string) => {
    const store = shell.inventory;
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
    const project = projectId;
    try {
      const settings = await shell.settings.client?.list(hostId ?? undefined);
      const saved = settings?.find((item) => item.id === `agents.${group}Args`)?.value;
      const args = parseAgentArguments(saved && "text" in saved ? saved.text : "");
      if (!args) throw new Error("Check the agent's launch arguments in Settings.");
      const placeNow = shell.tabs.launchPlace(target);
      if (
        placeNow.hostId !== hostId ||
        placeNow.path !== current.path ||
        placeNow.unavailable ||
        (orchestration && current.path !== place.path)
      )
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
        projectId: project,
        folder: taskCheckout?.path ?? current.path ?? null,
        ...(taskCheckout && { taskCheckout }),
        cli: cliId(group),
        executable: executable ?? null,
        args,
        ...(orchestration && { orchestration: {} }),
      };
      const defaultRuntime = settings?.find((item) => item.id === "agents.defaultRuntime")?.value;
      if (shell.tabs.agentRuntime(hostId, defaultRuntime?.text) === "plain") {
        if (orchestration)
          throw new Error("The launch runtime changed. Reopen New tab to review it.");
        shell.tabs.openPlainAgent(
          request,
          group === "custom"
            ? "Custom command"
            : (agentTools.find(([id]) => id === group)?.[1] ?? group),
          current.host,
        );
        return;
      }
      if (!hostId || !store) throw new Error("The tmux session inventory is unavailable.");
      const identity = JSON.stringify([
        hostId,
        project,
        request.folder,
        taskCheckout?.identity ?? null,
        group,
        executable,
        args,
        orchestration,
      ]);
      let pending = unclaimedStarts.get(shell);
      if (!pending) {
        pending = new Map();
        unclaimedStarts.set(shell, pending);
      }
      let agent = pending.get(identity);
      if (!agent) {
        const start = shell.agents().then((client) => client.start(request));
        const label = agentTools.find(([id]) => id === group)?.[1] ?? "Custom command";
        const created: UnattachedAgent = { request, label, start };
        agent = created;
        pending.set(identity, created);
        const attempts = pending;
        void start.catch(() => {
          if (attempts.get(identity) === created) attempts.delete(identity);
        });
      }
      await attachStarted(identity, agent);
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
  // Why no agent row runs: the place, or the host's guard helper.
  const reasonForAgent = (group: string) => {
    const waiting = retries.find(
      ([, agent]) => agent.request.cli === cliId(group) && agent.request.orchestration,
    );
    if (waiting) return `Choose Retry attaching ${waiting[1].label} to open its existing session.`;
    if (orchestration && (group === "custom" || group === "opencode"))
      return "This agent cannot enforce the run mode required for worktree and worker access.";
    if (place.unavailable || !guarded) return place.unavailable;
    if (guard.reason) return guard.reason;
    if (helper?.host === hostId && helper.readFailed)
      return "Could not read guarded launch availability. Reopen New tab to retry.";
    const row =
      helper?.host === hostId
        ? helper.capabilities?.find((entry) => entry.id === cliId(group))
        : undefined;
    if (!row) return "Guarded launch support has not been verified for this host.";
    if (row.guardedLaunch.state !== "available") return row.guardedLaunch.reason;
    if (group === "codex" && inventory?.host === hostId) {
      const version = inventory.value.probes.find((p) => p.group === "codex")?.data[0]?.version;
      if (version !== "0.172.0" && version !== "0.174.0") {
        return "Guarded Codex requires Codex CLI 0.172.0 or 0.174.0.";
      }
    }
    return undefined;
  };
  const agents: MenuEntry[] = [
    ...retries.map(([identity, agent]) => {
      const item: MenuItem = {
        label: `Retry attaching ${agent.label}`,
        hint: [
          agent.result?.runtimeId,
          agent.request.orchestration && agent.result && accessDescription(agent.result),
        ]
          .filter(Boolean)
          .join(" · "),
      };
      if (place.unavailable) item.reason = place.unavailable;
      else
        item.run = () => {
          void attachStarted(identity, agent).catch((error: unknown) =>
            shell.hosts.notify(error instanceof Error ? error.message : String(error)),
          );
        };
      return item;
    }),
    ...(canOrchestrate
      ? [
          {
            label: "Allow worktrees and workers",
            hint: "For this run",
            toggled: orchestration,
            icon: (
              <span
                aria-hidden="true"
                className="inline-flex size-4 items-center justify-center rounded-sm border"
              >
                {orchestration ? "✓" : ""}
              </span>
            ),
            run: () =>
              setOrchestrationChoice(orchestration ? undefined : { launcher, path: place.path }),
          },
        ]
      : []),
    ...(inventory?.host === hostId
      ? agentRows(
          inventory.value,
          expanded,
          () => setExpanded(!expanded),
          (url) => {
            void tauriLinks.open(url).catch((error) => shell.hosts.notify(String(error)));
          },
          reasonForAgent,
          (group) => void launch(group),
        )
      : [{ label: "Coding agent", icon: <AgentMark />, reason: NO_AGENTS }]),
    ...(!guarded && customExecutable
      ? [
          {
            label: "Custom command",
            hint: customExecutable,
            icon: <AgentMark />,
            ...(reasonForAgent("custom")
              ? { reason: reasonForAgent("custom")! }
              : { run: () => void launch("custom") }),
          },
        ]
      : []),
  ];
  const items = taskCheckout
    ? [...agents, ...guard.rows]
    : launcherEntries(place, shells, actions, agents, guard.rows);
  const head = (
    <>
      <strong>{place.host}</strong>
      <span>{taskCheckout?.path ?? place.path ?? "No project"}</span>
      {windowsProject && <span>Terminals start in the host's default folder</span>}
    </>
  );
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
              role={item.toggled === undefined ? undefined : "checkbox"}
              aria-checked={item.toggled}
              onClick={() => {
                if (item.expanded === undefined && item.toggled === undefined)
                  shell.tabs.closeTabLauncher(false);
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
      items={items}
      focusDisabled
      refocusOnOutside
      onClose={(refocus) => shell.tabs.closeTabLauncher(refocus)}
    />
  );
}
