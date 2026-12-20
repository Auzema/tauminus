// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Agents region of the sidebar (spec 9.2): the fixed groups of agent
// sessions, each row carrying its mark, its session, its project and host, the
// time it last changed, and a status icon whose name and tooltip say the word.
// A row opens its session (a real button; its menu button is a sibling), and a
// row menu offers Open, Mark read/unread, Session info and Cancel task. The
// list comes from the store; the names around a row come from the hosts, the
// projects and the inventory.

import {
  memo,
  useId,
  useMemo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import {
  AgentMark,
  AsksInput,
  Check,
  Dot,
  Layers,
  Server,
  Info,
  Minus,
  More,
  Offline,
  TerminalMark,
  Warning,
} from "@/design/icons.tsx";
import { IconButton } from "@/design/Button.tsx";
import { cx } from "@/design/cx.ts";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { type MenuItem, Menu, useMenu } from "@/design/Menu.tsx";
import { PhoneAgentRow } from "./PhoneAgentRow.tsx";
import { useFrame } from "@/app/Frame.tsx";
import { type AgentRowView, agentKeyId } from "@/ipc/agents.ts";
import type { Workbench } from "@/app/workbench.ts";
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
  groupByHost,
  inputCountLabel,
  inputKindText,
  type ListedAgent,
  statusLabel,
  statusWord,
  waitingForInput,
} from "./agents-list.ts";
import { AgentStatusIcon } from "./AgentStatusIcon.tsx";
import { RegionHead } from "@/features/sidebar/RegionHead.tsx";
import { cancelAgentAction, cancelReason } from "./cancel-action.tsx";
import { AGENTS_DEFAULT, type AgentsStore } from "./agents-store.ts";

export { AGENTS_DEFAULT };

/** Narrowest the Agents region shows, in percent of the sidebar height. */
export const AGENTS_MIN = 20;
/** Widest the Agents region shows, in percent of the sidebar height. */
export const AGENTS_MAX = 75;
/** How far one arrow key moves the divider, in percentage points. */
const AGENTS_STEP = 5;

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
function relativeTime(changedMs: number | null, now: number): string {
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

/** The Agents list and Needs input show the same name for a session. */
export function agentSessionName(
  shell: Workbench,
  row: AgentRowView,
  listed: InventorySession | undefined,
  plainNames: ReadonlyMap<string, string>,
): string {
  const key = row.key;
  return (
    listed?.name ??
    plainNames.get(agentKeyId(key)) ??
    (key.hostId === null ? undefined : shell.runtimeTabs.openTab(key.hostId, key)?.name) ??
    key.runtimeId
  );
}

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
  readonly sharedProject: (name: string) => boolean;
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
  const shared = new Set<string>();
  const firstHost = new Map<string, string | null>();
  for (const project of projects.projects) {
    if (firstHost.has(project.name) && firstHost.get(project.name) !== project.host)
      shared.add(project.name);
    else firstHost.set(project.name, project.host);
  }
  return {
    sharedProject: (name) => shared.has(name),
    host: (hostId) =>
      hostId === null
        ? "This computer"
        : (hostList.find((host) => host.id === hostId)?.label ?? hostId),
    project: (row, session) => rowProject(projects, row, session)?.name,
    session: (row) => listedSession(inventory, row),
  };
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
export function useOpenRow(shell: Workbench, dismiss: () => void) {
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

  const open = useCallback(
    async (target: OpenRow, accept?: () => boolean) => {
      if (busy.current || herdr || (accept && !accept())) return;
      const { row } = target;
      const hostId = row.key.hostId;
      const key = { instance: row.key.instance, runtimeId: row.key.runtimeId };
      // a. A live tab for the key, even when the row is stale: the agent's own
      // pane takes the focus, not the pane of the tab that had it. A plain
      // agent has no runtime tab: its live pane carries the key instead, on
      // This computer as on a saved host.
      if (hostId !== null && shell.tabs.showSessionPane(hostId, key, row.pane)) {
        dismiss();
        return;
      }
      const plain = shell.agentActivity.plainAgentPane(row.key);
      if (plain) {
        shell.tabs.showTab(plain.tab.id);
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
        const result = shell.tabs.attachRuntimeSession(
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
    },
    [dismiss, herdr, shell],
  );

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
        const result = shell.tabs.attachRuntimeSession(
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
const AgentRow = memo(function AgentRow({
  row,
  rowId,
  labels,
  when,
  shell,
  store,
  open,
  opening,
  menuId,
  phone,
}: {
  row: ListedAgent;
  rowId: string;
  labels: Labels;
  when: string;
  shell: Workbench;
  store: AgentsStore;
  open: (target: OpenRow) => void;
  opening: string | null;
  menuId?: string;
  phone: boolean;
}) {
  const menu = useMenu();
  const [phoneMenu, setPhoneMenu] = useState<symbol | null>(null);
  const activeMenu = menu.at ?? phoneMenu;
  const [muteResult, setMuteResult] = useState<{
    menu: NonNullable<typeof activeMenu>;
    value: boolean | "unavailable";
  }>();
  const muted = muteResult && muteResult.menu === activeMenu ? muteResult.value : "loading";
  const muteWrite = useRef<Promise<void> | undefined>(undefined);
  useEffect(() => {
    if (!activeMenu) return undefined;
    const currentMenu = activeMenu;
    let active = true;
    async function readMute() {
      try {
        await muteWrite.current;
        if (!active) return;
        const value = await store.muteNotices(row.key, null);
        if (active) setMuteResult({ menu: currentMenu, value });
      } catch (error) {
        if (active) {
          setMuteResult({ menu: currentMenu, value: "unavailable" });
          shell.toast(messageOf(error));
        }
      }
    }
    void readMute();
    return () => {
      active = false;
    };
  }, [activeMenu, row.key, shell, store]);
  const host = labels.host(row.key.hostId);
  const listed = labels.session(row);
  const project = labels.project(row, listed);
  const place = project === undefined ? host : `${project} on ${host}`;
  const subtitle = project && labels.sharedProject(project) ? place : (project ?? host);
  const cli = cliName(row.cli);
  const detail = [cli, host, listed?.runtime].filter(Boolean).join(" \u00b7 ");
  const kind = !row.cancelling && waitingForInput(row) ? inputKindText(row.inputKind) : null;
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
      shell.agentActivity.plainAgentPane(row.key)?.tab.id,
  );
  const plainNames = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getAgentNames);
  const session = useSyncExternalStore(subscribeTabs, () =>
    agentSessionName(shell, row, listed, plainNames),
  );
  const activate = () => open({ row, session, place });
  const nameParts = [session, `${cli}, ${place}`, statusLabel(row)];
  if (row.unseen) nameParts.push("Not opened yet");
  if (row.stale) nameParts.push("Last known");
  const accessible = nameParts.join(". ");

  const finished = row.result === "completed" || row.result === "failed";
  const unavailable = useSyncExternalStore(subscribeTabs, () => cancelReason(shell, row));
  const read: MenuItem = finished
    ? {
        label: row.unseen ? "Mark as read" : "Mark as unread",
        icon: row.unseen ? <Check /> : <Minus />,
        run: () =>
          row.unseen
            ? store.markRead(row.key, (message) => shell.toast(message))
            : store.markUnread(row.key),
      }
    : { label: "Mark as unread", icon: <Minus />, reason: "Only finished results can be unread" };
  const info: MenuItem =
    tabId !== undefined
      ? {
          label: "Session info",
          icon: <Info />,
          run: () => shell.tabs.showSessionInfo(tabId),
        }
      : { label: "Session info", icon: <Info />, reason: "Open the session first" };
  const cancel = cancelAgentAction(shell, row, "Cancel task", session, unavailable);
  const openItem: MenuItem = {
    label: "Open",
    icon: <TerminalMark />,
    ...(phone && opening !== null
      ? { reason: isOpening ? "Opening this session" : "Wait for the current session to open" }
      : { run: activate }),
  };

  const notifications: MenuItem =
    typeof muted === "boolean"
      ? {
          label: muted ? "Unmute session notifications" : "Mute session notifications",
          icon: <Info />,
          run: () => {
            muteWrite.current = store.muteNotices(row.key, !muted).then(
              () => {},
              (error: unknown) => shell.toast(messageOf(error)),
            );
          },
        }
      : {
          label: "Session notifications",
          icon: <Info />,
          reason:
            muted === "loading"
              ? "Checking notification setting?"
              : "Notification setting unavailable",
        };
  const entries = [openItem, notifications, read, info, "sep", cancel] as const;

  const content = (
    <button
      type="button"
      data-flyout-row
      data-tip-side={phone ? undefined : "right"}
      onClick={openItem.run}
      aria-disabled={(phone && opening !== null) || undefined}
      aria-label={accessible}
      data-tip={phone ? undefined : detail}
      aria-haspopup={phone ? undefined : menu.triggerProps["aria-haspopup"]}
      onContextMenu={
        phone
          ? undefined
          : (event) => {
              event.currentTarget.focus();
              menu.triggerProps.onContextMenu(event);
            }
      }
      onKeyDown={phone ? undefined : menu.triggerProps.onKeyDown}
      className={cx(
        "flex min-w-0 flex-1 gap-2 text-left outline-none focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus-border",
        !phone && "min-h-[42px] items-center rounded-(--tm-row-radius) px-2 leading-[15px]",
        phone && "items-center",
      )}
    >
      <span
        // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- an inline SVG icon has no <img> src; the span carries its accessible name
        role="img"
        aria-label={cli}
        data-tip={phone ? cli : detail}
        className={cx("inline-flex shrink-0 text-muted", !phone && "mt-0.5")}
      >
        <AgentIcon agent={cli} fallback={<AgentMark className="size-4" aria-hidden />} />
      </span>
      <span className={cx("flex min-w-0 flex-1 flex-col", !phone && "gap-px")}>
        <span className="flex items-center gap-1.5">
          <span
            className={cx(
              "truncate",
              row.unseen && !phone ? "font-semibold" : "font-medium",
              !phone && "text-[13px] text-foreground",
            )}
          >
            {session}
          </span>
          {phone && row.unseen && (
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
        {phone ? (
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
        ) : (
          <span className="truncate text-[11px] text-muted">
            {isOpening ? "Attaching…" : subtitle}
          </span>
        )}
        {phone && kind !== null && <span className="text-status-attention">{kind}</span>}
      </span>
      {phone && row.stale && (
        <span className="shrink-0 text-[length:var(--tm-fs-sm)] text-muted">last known</span>
      )}
      <span className="inline-flex shrink-0 flex-col items-end gap-1">
        {!phone && (
          <span className="min-w-[30px] text-right font-mono text-[11px] leading-none text-faint pointer-fine:group-focus-within:invisible pointer-fine:group-hover:invisible">
            {when}
          </span>
        )}
        <span className="inline-flex items-center gap-1">
          {!phone && row.stale && (
            <>
              <Offline className="size-[11px]" aria-hidden />
              <span className="sr-only">last known</span>
            </>
          )}
          <AgentStatusIcon status={{ kind: "row", row }} />
        </span>
      </span>
    </button>
  );
  if (phone)
    return (
      <PhoneAgentRow
        session={session}
        items={entries}
        sheetOpen={phoneMenu !== null}
        onSheetChange={(shown) => setPhoneMenu(shown ? Symbol() : null)}
        read={read}
        readSwipeLabel={row.unseen ? "Read" : "Unread"}
        cancel={cancel}
      >
        {content}
      </PhoneAgentRow>
    );
  return (
    <li
      id={rowId}
      className="group relative mx-1 flex items-center rounded-(--tm-row-radius) hover:bg-hover pointer-coarse:pr-6 [content-visibility:auto] [contain-intrinsic-block-size:auto_42px]"
    >
      {content}
      <span
        data-row-actions
        className="absolute top-0 right-0.5 flex opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 has-[[aria-expanded=true]]:opacity-100 pointer-coarse:opacity-100"
      >
        <IconButton
          size="sm"
          label={`Actions for ${session}`}
          icon={<More />}
          {...menu.buttonProps}
        />
      </span>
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
});

interface AgentsListProps {
  byHost?: boolean;
  phone?: boolean;
  store: AgentsStore;
  shell: Workbench;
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
export function AgentsList({
  byHost = false,
  store,
  shell,
  open,
  opening,
  menuId,
  phone = false,
}: AgentsListProps) {
  const listId = useId();
  const listRef = useRef<HTMLUListElement>(null);
  const previousGrouping = useRef(byHost);
  useLayoutEffect(() => {
    const body = listRef.current?.parentElement;
    if (body && !phone && previousGrouping.current !== byHost) body.scrollTop = 0;
    previousGrouping.current = byHost;
  }, [byHost, phone]);
  const snapshot = useSyncExternalStore(store.subscribe, store.getSnapshot);
  // Re-read the names around a row whenever the hosts, projects or inventory change.
  const hosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const projects = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const inventory = useSyncExternalStore(shell.inventory?.subscribe ?? noSubscribe, () =>
    shell.inventory?.getSnapshot(),
  );
  const labels = useMemo(() => labelsOf(hosts, projects, inventory), [hosts, projects, inventory]);
  // A live clock: the relative times advance once a minute, and never lag the last event.
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(timer);
  }, []);
  const at = Math.max(now, snapshot.at);

  if (snapshot.error !== undefined)
    // One line, as the reference: a small icon, the dim cause, a text Retry;
    // the whole message in the tooltip.
    return (
      <div
        role="alert"
        className="flex min-w-0 items-center gap-2 px-3.5 py-1.5 text-[12px] text-muted"
        data-tip={`Could not load agent sessions: ${snapshot.error}`}
      >
        <Warning size={12} aria-hidden className="shrink-0 text-error" />
        <span className="min-w-0 truncate">{snapshot.error}</span>
        <button
          type="button"
          onClick={() => store.retry()}
          className="h-5 shrink-0 rounded-sm px-1 text-[12px] font-medium text-accent hover:bg-hover hover:text-foreground"
        >
          Retry
        </button>
      </div>
    );
  if (!snapshot.loaded) return null;
  if (snapshot.groups.length === 0)
    return <p className="px-3.5 py-1.5 text-[12px] text-muted">No agent sessions</p>;
  // Sibling keys keep session controls mounted when a row changes group.
  // Phone groups keep their own surface and never switch to host ordering.
  const groups = byHost ? groupByHost(snapshot.rows, labels.host) : snapshot.groups;
  const items = groups.flatMap((group) => {
    const heading = (
      <h3
        id={`agents-group-${group.id}`}
        aria-label={`${group.heading} (${group.rows.length})`}
        className={cx(
          "flex items-center gap-2 font-semibold",
          phone
            ? "px-3.5 pt-2 pb-1 text-[length:var(--tm-fs-sm)]"
            : "mx-1 px-2 py-1 text-[12px] leading-4",
        )}
        style={{ color: `var(${group.colourToken})` }}
      >
        {phone ? group.heading : <span className="truncate">{group.heading}</span>}
        <span className="sr-only"> (</span>
        <span className="ml-auto font-normal text-faint">{group.rows.length}</span>
        <span className="sr-only">)</span>
      </h3>
    );
    const ids: string[] = [];
    const rows = group.rows.map((row) => {
      const key = agentKeyId(row.key);
      const rowId = listId + "-" + encodeURIComponent(key);
      ids.push(rowId);
      return (
        <AgentRow
          key={key}
          rowId={rowId}
          row={row}
          labels={labels}
          when={relativeTime(row.confirmedMs, at)}
          shell={shell}
          store={store}
          open={open}
          opening={opening}
          phone={phone}
          {...(menuId ? { menuId } : {})}
        />
      );
    });
    if (phone)
      return [
        <section key={group.id} aria-labelledby={`agents-group-${group.id}`}>
          {heading}
          <ul className="tm-phone-agent-group">{rows}</ul>
        </section>,
      ];
    rows.unshift(
      <li role="presentation" key={group.id}>
        <section aria-labelledby={`agents-group-${group.id}`}>
          {heading}
          {/* Expose the same grouping to assistive technology without remounting sessions. */}
          <ul aria-owns={ids.join(" ")} className="m-0 list-none p-0" />
        </section>
      </li>,
    );
    return rows;
  });
  return phone ? (
    <>{items}</>
  ) : (
    <ul ref={listRef} aria-label="Agent sessions" className="m-0 list-none p-0">
      {items}
    </ul>
  );
}

/**
 * The Agents region: a heading and the non-empty groups of sessions. Empty,
 * it says so on a muted line. It shows no search and no filter (9.2).
 */
export function AgentsRegion({ store, shell }: { store: AgentsStore; shell: Workbench }) {
  const chrome = useSyncExternalStore(store.subscribeChrome, store.getChrome);
  const { byHost } = chrome;
  const waiting = useSyncExternalStore(store.subscribe, () => store.getSnapshot().needsInput);
  // The count shows once the list has loaded; before that it would say 0 for a while.
  const count = useSyncExternalStore(store.subscribe, () => {
    const snapshot = store.getSnapshot();
    return snapshot.loaded ? snapshot.rows.length : undefined;
  });
  // The sheet's dismiss, so a successful open puts an open sheet away.
  const { dismiss } = useFrame();
  const { open, opening, dialog } = useOpenRow(shell, dismiss);

  const openTarget = useCallback((target: OpenRow) => void open(target), [open]);
  const heading = (
    <RegionHead
      label="Agents"
      count={count}
      open={!chrome.collapsed}
      onToggle={() => store.setCollapsed(!chrome.collapsed)}
      badge={
        // The rows show waiting sessions. Keep the count visible when the list is collapsed.
        waiting > 0 && (
          <span
            // oxlint-disable-next-line jsx-a11y/prefer-tag-over-role -- an inline SVG icon has no <img> src; the span carries its accessible name
            role="img"
            aria-label={inputCountLabel(waiting)}
            data-tip={inputCountLabel(waiting)}
            className={cx(
              "ml-auto inline-flex pl-2 text-status-attention [&_svg]:size-3.5",
              !chrome.collapsed &&
                "opacity-0 group-hover/region:opacity-100 group-focus-within/region:opacity-100 pointer-coarse:opacity-100",
            )}
          >
            <AsksInput aria-hidden />
          </span>
        )
      }
    >
      <AgentGrouping store={store} byHost={byHost} />
    </RegionHead>
  );

  if (chrome.collapsed) {
    return (
      <section aria-label="Agents" className="flex shrink-0 flex-col bg-surface-1 text-[13px]">
        {heading}
      </section>
    );
  }

  return (
    <section aria-label="Agents" className="flex min-h-0 flex-1 flex-col bg-surface-1 text-[13px]">
      {heading}
      <div className="min-h-0 flex-1 overflow-y-auto">
        <AgentsList
          byHost={byHost}
          store={store}
          shell={shell}
          open={openTarget}
          opening={opening}
        />
      </div>
      {dialog}
    </section>
  );
}

const noSubscribe = (): (() => void) => () => {};

export function AgentGrouping({ store, byHost }: { store: AgentsStore; byHost: boolean }) {
  return (
    <IconButton
      size="sm"
      label={byHost ? "Group agents by status" : "Group agents by host"}
      icon={byHost ? <Server /> : <Layers />}
      onClick={() => store.toggleGrouping()}
    />
  );
}
