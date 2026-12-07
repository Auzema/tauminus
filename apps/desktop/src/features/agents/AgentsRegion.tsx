// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Agents region of the sidebar (spec 9.2): the fixed groups of agent
// sessions, each row carrying its mark, its session, its project and host, the
// time it last changed, and a status icon whose name and tooltip say the word.
// A row opens its session (a real button; its menu button is a sibling), and a
// row menu offers Open, Mark read/unread, Session info and Cancel task. The
// list comes from the store; the names around a row come from the hosts, the
// projects and the inventory.

import { useCallback, useEffect, useRef, useState, useSyncExternalStore } from "react";

import {
  AgentMark,
  AsksInput,
  Cancelled,
  Check,
  CheckCircle,
  ChevronDown,
  ChevronRight,
  Dot,
  Failed,
  Info,
  Interrupted,
  Minus,
  More,
  NoResult,
  Power,
  Starting,
  TerminalMark,
  Unknown,
  Unconfirmed,
  Working,
} from "@/design/icons.tsx";
import { IconButton } from "@/design/Button.tsx";
import { type MenuEntry, Menu, useMenu } from "@/design/Menu.tsx";
import { useFrame } from "@/app/Frame.tsx";
import { type AgentRowView, agentKeyId } from "@/ipc/agents.ts";
import type { AppShell } from "@/app/shell.ts";
import type { HostsState } from "@/features/hosts/hosts-store.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import type { ProjectsSnapshot } from "@/features/hosts/projects-store.ts";
import type { InventorySnapshot } from "@/features/hosts/inventory-store.ts";
import { connectionOf } from "@/features/hosts/host-status.ts";
import { linkIsUp } from "@/features/hosts/inventory-store.ts";
import type { SessionInventoryView } from "@/ipc/inventory.ts";
import type { LinkView } from "@/ipc/host-links.ts";
import { HerdrAttachDialog } from "@/features/hosts/HerdrAttachDialog.tsx";
import { type SessionRef, sessionAttachReason } from "@/features/hosts/session-rows.ts";
import { HOME_PROJECT, type Placement } from "@/features/workspace/workspace.ts";

import {
  cliName,
  inputKindText,
  type ListedAgent,
  type StatusWord,
  statusLabel,
  statusWord,
} from "./agents-list.ts";
import { AGENTS_DEFAULT, type AgentsStore } from "./agents-store.ts";

export { AGENTS_DEFAULT };

/** Narrowest the Agents region shows, in percent of the sidebar height. */
export const AGENTS_MIN = 20;
/** Widest the Agents region shows, in percent of the sidebar height. */
export const AGENTS_MAX = 75;
/** How far one arrow key moves the divider, in percentage points. */
export const AGENTS_STEP = 5;

/** `share` rounded into [`AGENTS_MIN`, `AGENTS_MAX`]; a non-number takes the default. O(1). */
export function clampShare(share: number): number {
  if (!Number.isFinite(share)) return AGENTS_DEFAULT;
  return Math.min(AGENTS_MAX, Math.max(AGENTS_MIN, Math.round(share)));
}

/**
 * The Agents share after one key on the divider, or `undefined` for a key it
 * does not take. Up grows the region, Down shrinks it, both by
 * {@link AGENTS_STEP} and clamped. O(1).
 */
export function keyShare(share: number, key: string): number | undefined {
  switch (key) {
    case "ArrowUp":
      return clampShare(share + AGENTS_STEP);
    case "ArrowDown":
      return clampShare(share - AGENTS_STEP);
    default:
      return undefined;
  }
}

/**
 * The Agents share after a pointer drag of the divider to `y` px from the top
 * of a region `height` px tall: the share below the divider. O(1).
 */
export function dragShare(y: number, height: number): number {
  if (height <= 0) return AGENTS_DEFAULT;
  return clampShare(((height - y) / height) * 100);
}

/** A short relative form of `changedMs` against `now`, or `""` without one. O(1). */
export function relativeTime(changedMs: number | null, now: number): string {
  if (changedMs === null) return "";
  const seconds = Math.max(0, Math.round((now - changedMs) / 1000));
  if (seconds < 60) return "now";
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return `${minutes}m`;
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours}h`;
  return `${Math.round(hours / 24)}d`;
}

type InventorySession = SessionInventoryView["sessions"][number];

function listedSession(inventory: InventorySnapshot | undefined, row: AgentRowView) {
  const { hostId, instance, runtimeId } = row.key;
  return hostId === null
    ? undefined
    : inventory
        ?.get(hostId)
        ?.view?.sessions.find(
          (session) => session.instance === instance && session.id === runtimeId,
        );
}

function rowProject(projects: ProjectsSnapshot, row: AgentRowView, session?: InventorySession) {
  const placement = session?.placement;
  const id = row.projectId ?? (placement?.kind === "project" ? placement.projectId : null);
  return projects.projects.find((project) => project.id === id && project.host === row.key.hostId);
}

function agentPlacement(
  projects: ProjectsSnapshot,
  row: AgentRowView,
  session?: InventorySession,
): Placement {
  const project = rowProject(projects, row, session);
  return { host: project?.host ?? null, project: project?.id ?? HOME_PROJECT, kind: "agent" };
}

interface Labels {
  readonly host: (hostId: string | null) => string;
  readonly project: (row: AgentRowView, session?: InventorySession) => string | undefined;
  readonly session: (row: AgentRowView) => InventorySession | undefined;
}

/** The names around a row, read from the shell's store snapshots. */
export function labelsOf(
  hosts: HostsState,
  projects: ProjectsSnapshot,
  inventory: InventorySnapshot | undefined,
): Labels {
  const hostList = hosts.view.hosts;
  return {
    host: (hostId) =>
      hostId === null
        ? "This computer"
        : (hostList.find((host) => host.id === hostId)?.label ?? hostId),
    project: (row, session) => rowProject(projects, row, session)?.name,
    session: (row) => listedSession(inventory, row),
  };
}

/** The status icon: its own shape per status, with an accessible name and tooltip (9.2-R5). */
const STATUS_ICON: Record<StatusWord, (props: { className?: string }) => React.JSX.Element> = {
  "Needs input": AsksInput,
  Failed: Failed,
  Interrupted: Interrupted,
  Starting: Starting,
  Working: Working,
  "Cancelling…": Working,
  Completed: CheckCircle,
  Cancelled: Cancelled,
  "No result": NoResult,
  Unconfirmed: Unconfirmed,
  Unknown: Unknown,
};

function StatusIcon({ row }: { row: ListedAgent }) {
  const word = statusWord(row);
  const status = statusLabel(row);
  const label = `${status}${row.stale ? " (last known)" : ""}`;
  const Icon = STATUS_ICON[word];
  const colour =
    word === "Needs input"
      ? "text-status-attention"
      : word === "Failed"
        ? "text-danger"
        : "text-muted";
  return (
    <span
      // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- the span names an inline SVG
      role="img"
      aria-label={label}
      data-tip={label}
      className="inline-flex shrink-0 items-center gap-1"
    >
      <Icon className={`size-3 ${colour}`} aria-hidden />
      <span
        aria-hidden="true"
        className={row.cancelling ? "text-muted" : "hidden text-muted any-pointer-coarse:inline"}
      >
        {row.result !== null && row.activity !== "idle" ? status : word}
      </span>
    </span>
  );
}

/**
 * Buttons at a row's end. They show at rest on every pointer (D18): a row a
 * person scans shows its menu button before any hover or focus.
 */
function RowActions({ children }: { children: React.ReactNode }) {
  return (
    <span data-row-actions className="ml-auto flex shrink-0 items-center">
      {children}
    </span>
  );
}

export interface OpenRow {
  readonly row: AgentRowView;
  readonly session: string;
  readonly place: string;
}

/** The host link's state as the tree words it; "not connected" for the rest. */
function linkWord(link: LinkView | undefined): string {
  if (link?.kind === "removed") return "saved host removed";
  const connection = connectionOf(link);
  switch (connection?.kind) {
    case "connecting":
      return connection.syncing ? "reading host state" : "connecting";
    case "reconnecting":
      return "reconnecting";
    case "needsAttention":
    case "unreachable":
      return connection.reason;
    case "disabled":
      return "disabled";
    default:
      return "not connected";
  }
}

/**
 * Opens a row's session, in order: a live tab for the key, or the live pane
 * of a plain agent that carries the key; a host that is not connected
 * (nothing attaches, the row stays); a host of This computer with no tab
 * (attach is saved-host only today); else the session in the inventory for
 * its witness (a scan first when missing), a Herdr session keeping its
 * confirm dialog. A second click while one is opening does nothing. A tmux
 * session lands with the agent's own pane focused. The tree's open state
 * never changes and the row is not highlighted; on success the sheet
 * dismisses.
 */
export function useOpenRow(shell: AppShell, dismiss: () => void) {
  const [opening, setOpening] = useState<string | null>(null);
  const busy = useRef(false);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const [herdr, setHerdr] = useState<{ session: SessionRef; row: AgentRowView } | undefined>();

  const open = async (target: OpenRow) => {
    if (busy.current) return;
    const { row } = target;
    const hostId = row.key.hostId;
    const key = { instance: row.key.instance, runtimeId: row.key.runtimeId };
    // a. A live tab for the key, even when the row is stale: the agent's own
    // pane takes the focus, not the pane of the tab that had it. A plain
    // agent has no runtime tab: its live pane carries the key instead, on
    // This computer as on a saved host.
    if (hostId !== null && shell.showSessionPane(hostId, key, row.pane)) {
      dismiss();
      return;
    }
    const plain = shell.plainAgentPane(row.key);
    if (plain) {
      shell.showTab(plain.tab.id);
      shell.workspace.focusPane(plain.pane);
      dismiss();
      return;
    }
    // b. A saved host that is not connected: attach nothing, the row stays.
    if (hostId !== null) {
      const link = shell.getState().hostLinks.get(hostId);
      if (!linkIsUp(link)) {
        const host =
          shell.hosts.getSnapshot().view.hosts.find((h) => h.id === hostId)?.label ?? hostId;
        shell.toast(
          `Cannot attach ${target.session}: ${host} is ${linkWord(link)}. Last known status: ${statusWord(row)}`,
        );
        return;
      }
    }
    // c. This computer with no open tab: attach is saved-host only today.
    if (hostId === null) {
      shell.toast(
        `Cannot attach ${target.session}: attaching a session on This computer is not supported yet; only saved hosts can be attached`,
      );
      return;
    }
    const inventory = shell.inventory;
    if (!inventory) {
      shell.toast(`Cannot look up ${target.session}: the session inventory is not available`);
      return;
    }
    busy.current = true;
    setOpening(agentKeyId(row.key));
    try {
      const find = () => listedSession(inventory.getSnapshot(), row);
      let found = find();
      if (!found) {
        await inventory.scan(hostId);
        if (!mounted.current) return;
        found = find();
      }
      if (!found) {
        const host =
          shell.hosts.getSnapshot().view.hosts.find((h) => h.id === hostId)?.label ?? hostId;
        shell.toast(`Could not find ${target.session} on ${host}`);
        return;
      }
      const ref: SessionRef = {
        key: `${hostId}\u0000${found.instance}\u0000${found.id}`,
        host: hostId,
        runtime: found.runtime === "herdr" ? "herdr" : "tmux",
        instance: found.instance,
        id: found.id,
        witness: found.witness,
        name: found.name,
        windows: found.windows.length,
        metadataUnavailable: found.metadataUnavailable,
        ...(found.space === null ? {} : { space: found.space }),
      };
      const reason = sessionAttachReason(ref);
      if (reason !== undefined) {
        shell.toast(reason);
        return;
      }
      // A Herdr attach keeps its confirm dialog (ADR 0044).
      if (ref.runtime === "herdr") {
        setHerdr({ session: ref, row });
        return;
      }
      // The agent's pane takes the focus once the session attaches.
      shell.runtimeTabs.landOn(hostId, key, row.pane);
      const result = shell.attachRuntimeSession(
        hostId,
        key,
        ref.witness ?? 0,
        agentPlacement(shell.projects.getSnapshot(), row, found),
      );
      if (result.ok) dismiss();
      else shell.runtimeTabs.landOn(hostId, key, null);
    } catch (error) {
      if (mounted.current) shell.toast(`Could not open ${target.session}: ${messageOf(error)}`);
    } finally {
      busy.current = false;
      if (mounted.current) setOpening(null);
    }
  };

  const dialog = herdr ? (
    <HerdrAttachDialog
      session={herdr.session}
      host={
        shell.hosts.getSnapshot().view.hosts.find((h) => h.id === herdr.session.host)?.label ??
        herdr.session.host
      }
      onClose={() => setHerdr(undefined)}
      onAttach={() => {
        setHerdr(undefined);
        const result = shell.attachRuntimeSession(
          herdr.session.host,
          { instance: herdr.session.instance, runtimeId: herdr.session.id },
          herdr.session.witness ?? 0,
          agentPlacement(
            shell.projects.getSnapshot(),
            herdr.row,
            listedSession(shell.inventory?.getSnapshot(), herdr.row),
          ),
          {
            session: herdr.session.name,
            ...(herdr.session.space === undefined ? {} : { space: herdr.session.space }),
          },
        );
        if (result.ok) dismiss();
      }}
    />
  ) : null;

  return { open, opening, dialog };
}

/** One agent session: its mark, session, place, time and status. */
function AgentRow({
  row,
  labels,
  now,
  shell,
  store,
  open,
  opening,
  menuId,
}: {
  row: ListedAgent;
  labels: Labels;
  now: number;
  shell: AppShell;
  store: AgentsStore;
  open: (target: OpenRow) => void;
  opening: string | null;
  menuId?: string;
}) {
  const menu = useMenu();
  const host = labels.host(row.key.hostId);
  const listed = labels.session(row);
  const project = labels.project(row, listed);
  const place = project === undefined ? host : `${project} on ${host}`;
  const when = relativeTime(row.confirmedMs, now);
  const cli = cliName(row.cli);
  const kind =
    !row.cancelling && row.activity === "needsInput" ? inputKindText(row.inputKind) : null;
  const id = agentKeyId(row.key);
  const isOpening = opening === id;

  // The accessible name (9.2): the session, its CLI, its place and host, the
  // status word, and whether it is unseen and last known.
  const hostId = row.key.hostId;
  const key = { instance: row.key.instance, runtimeId: row.key.runtimeId };
  const subscribeTabs = useCallback(
    (listener: () => void) => {
      const offWorkspace = shell.workspace.subscribe(listener);
      const offShell = shell.subscribe(listener);
      const offTabs = shell.runtimeTabs.subscribe(listener);
      return () => {
        offWorkspace();
        offShell();
        offTabs();
      };
    },
    [shell],
  );
  const tabId = useSyncExternalStore(
    subscribeTabs,
    () =>
      (hostId === null ? undefined : shell.runtimeTabs.openTab(hostId, key)?.id) ??
      shell.plainAgentPane(row.key)?.tab.id,
  );
  const tabName = useSyncExternalStore(
    shell.tabNames.subscribe,
    () => tabId && shell.tabNames.nameOf(tabId),
  );
  const session = listed?.name ?? (tabName || row.key.runtimeId);
  const activate = () => open({ row, session, place });
  const nameParts = [session, `${cli}, ${place}`, statusLabel(row)];
  if (row.unseen) nameParts.push("Not opened yet");
  if (row.stale) nameParts.push("Last known");
  const accessible = nameParts.join(". ");

  const finished = row.result === "completed" || row.result === "failed";
  const link = useSyncExternalStore(shell.subscribe, () =>
    hostId === null ? undefined : shell.getState().hostLinks.get(hostId),
  );
  const cancelReason = row.cancelling
    ? "Waiting for confirmation from the agent"
    : row.activity === "starting" || row.activity === "working" || row.activity === "needsInput"
      ? row.cli === "custom" || row.cli === null
        ? "This agent has no known cancel key"
        : row.stale || (hostId !== null && !linkIsUp(link))
          ? `${host} is not connected`
          : row.key.runtimeId === "pty"
            ? "Cancel task requires a verified tmux agent pane"
            : undefined
      : "Nothing to cancel";

  const entries: MenuEntry[] = [
    { label: "Open", icon: <TerminalMark />, run: activate },
    finished
      ? {
          label: row.unseen ? "Mark as read" : "Mark as unread",
          icon: row.unseen ? <Check /> : <Minus />,
          run: () =>
            row.unseen
              ? store.markRead(row.key, (message) => shell.toast(message))
              : store.markUnread(row.key),
        }
      : { label: "Mark as unread", icon: <Minus />, reason: "Only finished results can be unread" },
    tabId !== undefined
      ? {
          label: "Session info",
          icon: <Info />,
          run: () => shell.showSessionInfo(tabId),
        }
      : { label: "Session info", icon: <Info />, reason: "Open the session first" },
    "sep",
    cancelReason === undefined
      ? {
          label: "Cancel task",
          icon: <Power />,
          danger: true,
          run: () => {
            void store.cancel(row.key, (reason) => {
              shell.toast(`Cancel task for ${session}: ${reason}`);
            });
          },
        }
      : { label: "Cancel task", icon: <Power />, danger: true, reason: cancelReason },
  ];

  return (
    <li className="group relative flex items-center gap-2 px-3.5 py-1.5 hover:bg-hover">
      <button
        type="button"
        data-flyout-row
        onClick={activate}
        aria-label={accessible}
        aria-haspopup={menu.triggerProps["aria-haspopup"]}
        onContextMenu={(event) => {
          event.currentTarget.focus();
          menu.triggerProps.onContextMenu(event);
        }}
        onKeyDown={(event) => menu.triggerProps.onKeyDown(event)}
        className="flex min-w-0 flex-1 items-center gap-2 text-left outline-none focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus-border"
      >
        <span
          // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- an inline SVG icon has no <img> src; the span carries its accessible name
          role="img"
          aria-label={cli}
          data-tip={cli}
          className="inline-flex shrink-0 text-muted"
        >
          <AgentMark className="size-4" aria-hidden />
        </span>
        <span className="flex min-w-0 flex-1 flex-col">
          <span className="flex items-center gap-1.5">
            <span className="truncate font-medium">{session}</span>
            {row.unseen && (
              <span
                // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- an inline SVG icon has no <img> src; the span carries its accessible name
                role="img"
                aria-label="Unseen"
                data-tip="Unseen"
                className="inline-flex shrink-0"
              >
                <Dot weight="fill" size={8} className="text-status-attention" aria-hidden />
              </span>
            )}
          </span>
          <span className="truncate text-muted">
            {isOpening ? (
              "Attaching\u2026"
            ) : (
              <>
                {place}
                {when && `, ${when}`}
              </>
            )}
          </span>
          {kind !== null && <span className="text-status-attention">{kind}</span>}
        </span>
        {row.stale && (
          <span className="shrink-0 text-[length:var(--tm-fs-sm)] text-muted">last known</span>
        )}
        <StatusIcon row={row} />
      </button>
      <RowActions>
        <IconButton
          size="sm"
          label={`Actions for ${session}`}
          icon={<More />}
          {...menu.buttonProps}
        />
      </RowActions>
      {menu.at && (
        <Menu
          {...(menuId ? { id: menuId } : {})}
          x={menu.at.x}
          y={menu.at.y}
          label={`Actions for ${session}`}
          items={entries}
          opener={menu.at.opener}
          onClose={(refocus) => {
            menu.close(false);
            if (refocus) menu.at?.opener.focus();
          }}
        />
      )}
    </li>
  );
}

export interface AgentsListProps {
  store: AgentsStore;
  shell: AppShell;
  open: (target: OpenRow) => void;
  opening: string | null;
  /** The flyout's menu id, so a row menu's portal does not read as outside it. */
  menuId?: string;
}

/**
 * The Agents list body: the load error, the empty line, or the non-empty
 * groups of rows. The sidebar region and the rail flyout render the same
 * rows through this. It reads the store, the names around a row and a live
 * clock, so the relative times advance once a minute.
 */
export function AgentsList({ store, shell, open, opening, menuId }: AgentsListProps) {
  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot);
  // Re-read the names around a row whenever the hosts, projects or inventory change.
  const hosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const projects = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const inventory = useSyncExternalStore(shell.inventory?.subscribe ?? noSubscribe, () =>
    shell.inventory?.getSnapshot(),
  );
  const labels = labelsOf(hosts, projects, inventory);
  // A live clock: the relative times advance once a minute, and never lag the last event.
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, []);
  const at = Math.max(now, snapshot.at);

  if (snapshot.error !== undefined)
    return (
      <p className="px-3.5 py-1.5 text-muted">Could not load agent sessions: {snapshot.error}</p>
    );
  if (!snapshot.loaded) return null;
  if (snapshot.groups.length === 0)
    return <p className="px-3.5 py-1.5 text-muted">No agent sessions</p>;
  return (
    <>
      {snapshot.groups.map((group) => (
        <section
          key={group.id}
          aria-labelledby={`agents-group-${group.id}`}
          className="flex flex-col"
        >
          <h3
            id={`agents-group-${group.id}`}
            className="px-3.5 pt-2 pb-1 text-[length:var(--tm-fs-sm)] font-semibold"
            style={{ color: `var(${group.colourToken})` }}
          >
            {group.heading} ({group.rows.length})
          </h3>
          <ul className="m-0 list-none p-0">
            {group.rows.map((row) => (
              <AgentRow
                key={agentKeyId(row.key)}
                row={row}
                labels={labels}
                now={at}
                shell={shell}
                store={store}
                open={open}
                opening={opening}
                {...(menuId ? { menuId } : {})}
              />
            ))}
          </ul>
        </section>
      ))}
    </>
  );
}

/**
 * The Agents region: a heading and the non-empty groups of sessions. Empty,
 * it says so on a muted line. It shows no search and no filter (9.2).
 */
export function AgentsRegion({ store, shell }: { store: AgentsStore; shell: AppShell }) {
  const chrome = useSyncExternalStore(store.subscribeChrome, store.getChrome);
  // The sheet's dismiss, so a successful open puts an open sheet away.
  const { dismiss } = useFrame();
  const { open, opening, dialog } = useOpenRow(shell, dismiss);

  const heading = (
    <h2 className="flex-1 text-[13px] font-semibold tracking-[-0.005em]">
      <button
        type="button"
        aria-expanded={!chrome.collapsed}
        onClick={() => store.setCollapsed(!chrome.collapsed)}
        className="flex items-center gap-1"
      >
        {chrome.collapsed ? (
          <ChevronRight className="size-3 text-muted" aria-hidden />
        ) : (
          <ChevronDown className="size-3 text-muted" aria-hidden />
        )}
        Agents
      </button>
    </h2>
  );

  if (chrome.collapsed) {
    return (
      <section
        aria-label="Agents"
        className="flex shrink-0 flex-col overflow-y-auto bg-surface-1 text-[13px]"
      >
        <div className="flex h-11 shrink-0 items-center pr-2 pl-3.5">{heading}</div>
      </section>
    );
  }

  return (
    <section
      aria-label="Agents"
      className="flex min-h-0 flex-1 flex-col overflow-y-auto bg-surface-1 text-[13px]"
    >
      <div className="flex h-11 shrink-0 items-center pr-2 pl-3.5">{heading}</div>
      <AgentsList
        store={store}
        shell={shell}
        open={(target) => void open(target)}
        opening={opening}
      />
      {dialog}
    </section>
  );
}

const noSubscribe = (): (() => void) => () => {};
