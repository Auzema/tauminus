// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The tab strip above the work area: the tabs of the shown project only,
// each with its menu and Close button, "+" right after the last tab, and the
// Pane layout button at the right. "+" opens the launcher (spec 7.2). A vertical wheel scrolls the strip
// sideways; the selected tab is kept in view. Tabs reorder by drag and drop
// within the strip, and the order is saved with the workspace (ADR 0042).

import {
  type KeyboardEvent,
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";

import { IconButton } from "@/design/Button.tsx";
import { cx } from "@/design/cx.ts";
import {
  type IconProps,
  AsksInput,
  Close,
  Dot,
  File,
  HerdrMark,
  Layers,
  MoreVertical,
  Plus,
  RemoteMark,
  SerialMark,
  TerminalTab,
  Warning,
  WebPage,
} from "@/design/icons.tsx";
import { Menu, useMenu } from "@/design/Menu.tsx";
import { Pill } from "@/design/Pill.tsx";
import { AgentIcon, ShellIcon } from "@/design/BrandMark.tsx";
import type { SessionSpec } from "@/ipc/sessions.ts";
import { displayChord } from "@/features/keymap/keymap.ts";
import { TAB_ACTIVITY_LABEL, useTabActivity } from "./tab-activity.ts";
import { type PaneAttention } from "@/features/terminal/activity.ts";
import type { Workbench } from "@/app/workbench.ts";

import { Launcher } from "./Launcher.tsx";
import { LayoutMenu } from "./LayoutMenu.tsx";
import { ShareMark } from "./ShareDialog.tsx";
import { paneAgent } from "@/features/agents/pane-agent.ts";
import { tabAgentName, tabAgentStatus } from "./AgentTabStatus.tsx";
import { AgentStatusIcon } from "@/features/agents/AgentStatusIcon.tsx";
import { paneIds } from "./layout.ts";
import { LIFECYCLE_LABEL, type OriginKind, tabLifecycleOf, tabOriginOf } from "./origin.ts";
import { useKeymap } from "@/app/use-keymap.ts";

import { PaneRenameDialog, TabRenameField, tabActions, tabCancelReason } from "./TabActions.tsx";
import type { Tab } from "./workspace.ts";

/** Each mark has its own shape and name, so none is told apart by color alone (D29). */
const MARKS: Record<
  Exclude<PaneAttention, "idle">,
  { label: string; icon: (id: string) => React.ReactNode }
> = {
  unread: {
    label: TAB_ACTIVITY_LABEL.unread,
    icon: (id) => (
      <Dot
        {...named(id, TAB_ACTIVITY_LABEL.unread)}
        weight="fill"
        size={8}
        className="text-accent"
      />
    ),
  },
  waiting: {
    label: TAB_ACTIVITY_LABEL.waiting,
    icon: (id) => (
      <AsksInput
        {...named(id, TAB_ACTIVITY_LABEL.waiting)}
        weight="fill"
        size={12}
        className="text-status-attention"
      />
    ),
  },
  error: {
    label: TAB_ACTIVITY_LABEL.error,
    icon: (id) => (
      <Warning
        {...named(id, TAB_ACTIVITY_LABEL.error)}
        weight="fill"
        size={12}
        className="text-danger"
      />
    ),
  },
};

/** The origin marks: each kind its own shape, with its words as the name. */
const ORIGIN_ICONS: Record<OriginKind, (props: IconProps) => React.ReactNode> = {
  plain: (props) => <span {...{ title: props["aria-label"] }}>PTY</span>,
  tmux: (props) => <Layers {...props} />,
  herdr: (props) => <HerdrMark {...props} />,
  serial: (props) => <SerialMark {...props} />,
  remote: (props) => <RemoteMark {...props} />,
};

/** The production mark's name: the pill reads prod, this says what it means. */
export const PROD_LABEL = "Production host, commands are checked before they run";

/** An icon read as an image with a name, for the marks that carry meaning. */
function named(id: string, label: string) {
  return { id, role: "img", "aria-hidden": false, "aria-label": label } as const;
}

interface TabStripProps {
  shell: Workbench;
  files?: FileTabsView | undefined;
}

const noSubscribe = () => () => {};

/** A tab's More and Close: 20 px and dim, as in the reference. */
const TAB_BUTTON = "size-5 text-faint hover:text-foreground [&_svg]:size-3";

/** One of the project's files, as a tab after its terminal tabs. */
export interface FileTabView {
  readonly path: string;
  /** Not kept yet: the next file opened takes its place. */
  readonly preview: boolean;
  readonly dirty: boolean;
  /** Its file covers the work area: it is the selected tab. */
  readonly selected: boolean;
}

/** The project's file tabs and what picking them does. */
export interface FileTabsView {
  readonly tabs: readonly FileTabView[];
  readonly onShow: (path: string) => void;
  /** A terminal tab was picked: the file steps back. */
  readonly onHide: () => void;
  readonly onClose: (path: string) => void;
  /** A preview becomes a kept tab. */
  readonly onKeep: (path: string) => void;
}

export function TabStrip({ shell, files }: TabStripProps) {
  const { workspace } = shell;
  const { tabs: all, activeTabId } = useSyncExternalStore(
    workspace.subscribe,
    workspace.getSnapshot,
  );
  const names = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getSnapshot);
  const { maximized, tabLauncher } = useSyncExternalStore(shell.subscribe, shell.getState);
  const keymap = useKeymap(shell);
  const active = all.find((t) => t.id === activeTabId);
  // Read from `all`, so a change to any tab of the strip renders it again.
  const group = active ? workspace.groupKey(active) : undefined;
  const tabs = group === undefined ? [] : all.filter((t) => workspace.groupKey(t) === group);
  const [renaming, setRenaming] = useState<string | undefined>();
  const [dragged, setDragged] = useState<string | undefined>();
  const list = useRef<HTMLDivElement>(null);

  // The selected tab stays in view, however far the strip scrolled: when
  // the selection changes, when tabs move or are renamed, when the strip
  // narrows with the window, and when a tab grows.
  const fileTabs = files?.tabs ?? [];
  const selectedFile = fileTabs.find((f) => f.selected);
  const selectedId = selectedFile ? fileTabId(selectedFile.path) : activeTabId;
  const order = [
    ...tabs.map((t) => `${t.id}\u0000${names.get(t.id) ?? ""}`),
    ...fileTabs.map((f) => fileTabId(f.path)),
  ].join("\u0001");
  useEffect(() => {
    const el = list.current;
    if (selectedId === undefined || !el) return undefined;
    const reveal = () =>
      el
        .querySelector<HTMLElement>(`[data-tab-wrap="${CSS.escape(selectedId)}"]`)
        ?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
    reveal();
    if (typeof ResizeObserver === "undefined") return undefined;
    // A tab that grows, as when it gains a mark, can push the selection out
    // without the strip changing size, so each tab is watched too. O(t).
    const observer = new ResizeObserver(reveal);
    observer.observe(el);
    for (const wrapper of el.querySelectorAll("[data-tab-wrap]")) observer.observe(wrapper);
    return () => observer.disconnect();
    // oxlint-disable-next-line react/exhaustive-effect-dependencies -- `order` is the trigger: tabs moved or renamed
  }, [selectedId, order]);

  const focusTab = (tabId: string) =>
    list.current
      ?.querySelector<HTMLElement>(`[role="tab"][data-tab-id="${CSS.escape(tabId)}"]`)
      ?.focus();

  // File tabs come after the terminal tabs in the arrow-key order.
  const ids = [...tabs.map((t) => t.id), ...fileTabs.map((f) => fileTabId(f.path))];
  const onKeyDown = (event: KeyboardEvent<HTMLElement>, index: number) => {
    const to =
      event.key === "ArrowRight"
        ? index + 1
        : event.key === "ArrowLeft"
          ? index - 1
          : event.key === "Home"
            ? 0
            : event.key === "End"
              ? ids.length - 1
              : undefined;
    if (to !== undefined && ids.length > 0) {
      event.preventDefault();
      const next = ids[(to + ids.length) % ids.length];
      if (next) focusTab(next);
    }
  };

  const newTabHint = keymap.chords("tab.new")[0];
  return (
    // No line under the strip: tone and space set it apart. Its 8 px gutter
    // is the work area's, so the first tab starts where the pane card does.
    <div className="flex h-[38px] min-w-0 shrink-0 items-center gap-1 bg-surface-1 px-2 pt-1 text-[12px] select-none">
      {/* The strip scrolls inside itself; New tab follows the last tab and
      stays in view at the right edge while the strip scrolls. */}
      <div
        ref={list}
        // Scrolling a tab into view leaves room for the New tab button stuck at the right.
        className="flex h-full min-w-0 flex-1 items-center overflow-x-auto overflow-y-hidden [scroll-padding-inline-end:2.25rem] [scrollbar-width:none]"
        onWheel={(event) => {
          // A vertical wheel scrolls the strip sideways; the page never does.
          const el = event.currentTarget;
          if (Math.abs(event.deltaY) > Math.abs(event.deltaX) && el.scrollWidth > el.clientWidth) {
            el.scrollLeft += event.deltaY;
          }
        }}
      >
        <div
          role="tablist"
          aria-label="Terminal tabs"
          data-testid="tab-strip"
          className="flex h-6 shrink-0 items-stretch gap-0.5"
        >
          {tabs.map((tab, index) => (
            <TabItem
              key={tab.id}
              shell={shell}
              tab={tab}
              name={names.get(tab.id) || "Terminal"}
              selected={tab.id === selectedId}
              onPick={files?.onHide}
              maximized={maximized === tab.id}
              renaming={renaming === tab.id}
              dragging={dragged !== undefined}
              onRename={() => setRenaming(tab.id)}
              onRenamed={(name) => {
                if (name !== undefined) workspace.renameTab(tab.id, name);
                setRenaming(undefined);
                requestAnimationFrame(() => focusTab(tab.id));
              }}
              onKeyDown={(event) => onKeyDown(event, index)}
              onDragStart={() => setDragged(tab.id)}
              onDragEnd={() => setDragged(undefined)}
              onDrop={() => {
                if (dragged) workspace.moveTabTo(dragged, tab.id);
                setDragged(undefined);
              }}
            />
          ))}
          {files &&
            fileTabs.map((file, index) => (
              <FileTab
                key={file.path}
                file={file}
                files={files}
                onKeyDown={(event) => onKeyDown(event, tabs.length + index)}
              />
            ))}
        </div>
        <IconButton
          label="New tab"
          size="sm"
          className="sticky right-0 ml-0.5 shrink-0 self-center bg-surface-1 text-muted hover:bg-hover hover:text-foreground"
          {...(active?.diff
            ? { disabled: true, reason: "Select a terminal tab to use the launcher." }
            : {})}
          icon={<Plus />}
          {...(newTabHint
            ? { kbd: `${displayChord(newTabHint, shell.platform)} for a local terminal` }
            : {})}
          aria-haspopup="menu"
          aria-expanded={tabLauncher?.fromStrip ?? false}
          onClick={(event) => shell.tabs.openTabLauncher(event.currentTarget)}
        />
      </div>
      {tabLauncher ? <Launcher shell={shell} launcher={tabLauncher} /> : null}
      <div className="flex shrink-0 items-center">
        <LayoutMenu shell={shell} />
      </div>
    </div>
  );
}

interface TabItemProps {
  shell: Workbench;
  tab: Tab;
  name: string;
  selected: boolean;
  maximized: boolean;
  renaming: boolean;
  /** A tab of this strip is being dragged. */
  dragging: boolean;
  onRename: () => void;
  /** The rename ended: with the typed name, or `undefined` when cancelled. */
  onRenamed: (name: string | undefined) => void;
  onKeyDown: (event: KeyboardEvent<HTMLElement>) => void;
  onDragStart: () => void;
  onDragEnd: () => void;
  onDrop: () => void;
  /** The user picked this tab, by click or key. */
  onPick?: (() => void) | undefined;
}

function TabItem({
  shell,
  tab,
  name,
  selected,
  maximized,
  renaming,
  dragging,
  onRename,
  onRenamed,
  onKeyDown,
  onDragStart,
  onDragEnd,
  onDrop,
  onPick,
}: TabItemProps) {
  const { workspace } = shell;
  const menu = useMenu();
  const keymap = useKeymap(shell);
  // The menu's Copy Path/Reference level, and Rename Pane…'s dialog.
  const [copyOpen, setCopyOpen] = useState(false);
  const [renamingPane, setRenamingPane] = useState<string | undefined>(undefined);
  // The most urgent thing that happened in any of its panes while hidden.
  const subscribePanes = useCallback(
    (listener: () => void) => {
      const stops = paneIds(tab.root).map(
        (id) => workspace.terminal(id)?.subscribe(listener) ?? (() => {}),
      );
      return () => {
        for (const stop of stops) stop();
      };
    },
    [workspace, tab.root],
  );
  const recording = useSyncExternalStore(subscribePanes, () =>
    paneIds(tab.root).some((pane) => !!workspace.terminal(pane)?.getRecording()),
  );
  const recordingId = `tab-recording-${tab.id}`;
  const activity = useTabActivity(shell, tab);
  const mark = selected || activity === "idle" ? undefined : MARKS[activity];
  const markId = `tab-mark-${tab.id}`;
  // Marked when any of its panes is on a production host, not just the focused one.
  const subscribeGuards = useCallback(
    (listener: () => void) => {
      const stops = paneIds(tab.root).map(
        (id) => workspace.terminal(id)?.subscribeGuard(listener) ?? (() => {}),
      );
      return () => {
        for (const stop of stops) stop();
      };
    },
    [workspace, tab.root],
  );
  const guarded = useSyncExternalStore(subscribeGuards, () =>
    paneIds(tab.root).some((id) => workspace.terminal(id)?.guarded ?? false),
  );
  const prodId = `tab-prod-${tab.id}`;
  const originId = `tab-origin-${tab.id}`;
  // A pane's session kind never changes, but an attach can name its session
  // and space: the origin follows the panes' specs, the layout and the host
  // the tab is shown under.
  const subscribeSpecs = useCallback(
    (listener: () => void) => {
      const stops = paneIds(tab.root).map(
        (id) => workspace.terminal(id)?.subscribeSpec(listener) ?? (() => {}),
      );
      return () => {
        for (const stop of stops) stop();
      };
    },
    [workspace, tab.root],
  );
  const placeHost = shell.tabs.tabPlace(tab).host;
  const originNow = () =>
    tabOriginOf(
      paneIds(tab.root).map((id) => workspace.terminal(id)?.spec),
      placeHost,
    );
  // Read as plain values, so a render sees the change.
  const originKind = useSyncExternalStore(subscribeSpecs, () => originNow()?.kind);
  const originLabel = useSyncExternalStore(subscribeSpecs, () => originNow()?.label);
  // The agent can change when a pane opens, when focus moves or when evidence arrives.
  const subscribeAgent = useCallback(
    (listener: () => void) => {
      const stopSpecs = subscribeSpecs(listener);
      const stopPanes = subscribePanes(listener);
      const stopStore = shell.agentSessions?.subscribe(listener);
      const stopRuntime = shell.runtimeTabs.subscribe(listener);
      return () => {
        stopSpecs();
        stopPanes();
        stopStore?.();
        stopRuntime();
      };
    },
    [subscribeSpecs, subscribePanes, shell],
  );
  // An agent CLI typed in a plain local shell, which the agents list does not know.
  const typedAgent = useSyncExternalStore(
    subscribePanes,
    () => workspace.terminal(tab.focused)?.foregroundAgent,
  );
  const agentStatus = useSyncExternalStore(subscribeAgent, () =>
    tabAgentStatus(shell, tab, maximized),
  );
  // Evidence, pane attachment and host reachability can change while the menu stays open.
  const subscribeMenu = useCallback(
    (listener: () => void) => {
      const stopAgent = subscribeAgent(listener);
      const stopShell = shell.subscribe(listener);
      return () => {
        stopAgent();
        stopShell();
      };
    },
    [shell, subscribeAgent],
  );
  const menuAgent = useSyncExternalStore(menu.at ? subscribeAgent : noSubscribe, () =>
    menu.at ? paneAgent(shell, tab.focused, "last-known") : undefined,
  );
  const cancelUnavailable = useSyncExternalStore(menu.at ? subscribeMenu : noSubscribe, () =>
    menu.at ? tabCancelReason(shell, tab, menuAgent) : undefined,
  );
  const agentStatusId = `tab-agent-status-${tab.id}`;
  const origin =
    originKind === undefined || originLabel === undefined
      ? undefined
      : { kind: originKind, label: originLabel };
  const lifecycle = tabLifecycleOf(paneIds(tab.root).map((id) => workspace.terminal(id)?.spec));
  // The tab's name overrides what it holds, so the marks describe it.
  const described = [
    recording ? recordingId : undefined,
    agentStatus ? agentStatusId : undefined,
    origin ? originId : undefined,
    guarded ? prodId : undefined,
    mark ? markId : undefined,
  ]
    .filter(Boolean)
    .join(" ");

  const closeBinding = keymap.chords("tab.close")[0];
  const closeChord = closeBinding && displayChord(closeBinding, shell.platform);

  return (
    <div
      role="presentation"
      data-tab-wrap={tab.id}
      data-selected={selected}
      data-guarded={guarded}
      draggable={!renaming}
      className={cx(
        // The selected tab is a pill on the strip, no outline.
        "group relative flex h-full max-w-[220px] min-w-0 shrink-0 items-center rounded-md transition-colors",
        selected
          ? "bg-surface-3 font-medium text-foreground"
          : "text-muted hover:bg-hover hover:text-foreground",
      )}
      onDragStart={(event) => {
        event.dataTransfer.effectAllowed = "move";
        // Some engines start no drag without data.
        event.dataTransfer.setData("text/plain", name);
        onDragStart();
      }}
      onDragEnd={onDragEnd}
      onDragOver={(event) => {
        if (dragging) event.preventDefault();
      }}
      onDrop={(event) => {
        event.preventDefault();
        onDrop();
      }}
    >
      {guarded && (
        <span
          aria-hidden="true"
          className="pointer-events-none absolute inset-x-0 top-0 h-0.5 rounded-t-lg bg-prod"
        />
      )}
      {renaming ? (
        <TabRenameField
          className="mx-2 w-36"
          initial={tab.name ?? name}
          // Kept as it opened, a name read from the pane is not frozen into the
          // tab, even when the program changed its title meanwhile.
          onDone={(typed, unchanged) =>
            onRenamed(unchanged && tab.name === undefined ? undefined : typed)
          }
        />
      ) : (
        <button
          type="button"
          role="tab"
          id={`tab-${tab.id}`}
          data-tab-id={tab.id}
          data-lifecycle={lifecycle}
          data-lifecycle-label={lifecycle ? LIFECYCLE_LABEL[lifecycle] : undefined}
          data-activity={activity}
          aria-selected={selected}
          aria-label={name}
          aria-describedby={described || undefined}
          tabIndex={selected ? 0 : -1}
          data-tip={name}
          className="flex h-full min-w-0 flex-1 items-center gap-1.5 pr-1 pl-2 outline-none focus-visible:ring-2 focus-visible:ring-focus-border focus-visible:ring-inset"
          {...menu.triggerProps}
          onClick={() => {
            onPick?.();
            workspace.activateTab(tab.id);
            shell.focusActivePane();
          }}
          // After the frame in which the click focuses the pane, or the
          // field would open and at once lose its focus to the pane.
          onDoubleClick={() => requestAnimationFrame(onRename)}
          // A middle press would start the browser's autoscroll.
          onMouseDown={(event) => {
            if (event.button === 1) event.preventDefault();
          }}
          onAuxClick={(event) => {
            // A pinned tab closes from its menu only.
            if (event.button === 1 && !tab.pinned) {
              event.preventDefault();
              shell.tabs.requestCloseTab(tab.id);
            }
          }}
          onKeyDown={(event) => {
            menu.triggerProps.onKeyDown(event);
            if (event.defaultPrevented) return;
            if (event.key === "F2") {
              event.preventDefault();
              onRename();
            } else if (event.key === "Enter" || event.key === " ") {
              event.preventDefault();
              onPick?.();
              workspace.activateTab(tab.id);
              shell.focusActivePane();
            } else {
              onKeyDown(event);
            }
          }}
        >
          {tab.kind === "preview" ? (
            <WebPage className="size-3.5 shrink-0" />
          ) : (
            <AgentIcon
              agent={tabAgentName(agentStatus) ?? typedAgent}
              size={14}
              fallback={
                <ShellIcon
                  name={shellName(workspace.terminal(tab.focused)?.spec, name)}
                  size={14}
                  fallback={
                    <TerminalTab
                      className={cx("size-3.5 shrink-0", selected ? "text-muted" : "text-faint")}
                    />
                  }
                />
              }
            />
          )}
          <span className="min-w-0 flex-1 truncate">{name}</span>
          <ShareMark shell={shell} tab={tab} />
          {tab.pinned && (
            <span
              data-tip="Pinned. Close it from the tab menu."
              data-pinned
              className="flex size-3.5 shrink-0 items-center justify-center text-faint"
            >
              <PinMark />
            </span>
          )}
          {recording && (
            <span id={recordingId} className="text-xs text-error">
              Recording
            </span>
          )}
          {agentStatus && <AgentStatusIcon id={agentStatusId} status={agentStatus} />}
          {origin && (
            <span
              data-tip={origin.label}
              data-origin={origin.kind}
              className="flex size-3.5 shrink-0 items-center justify-center text-faint"
            >
              {ORIGIN_ICONS[origin.kind]({ size: 13, ...named(originId, origin.label) })}
            </span>
          )}
          {guarded && (
            <span data-tip={PROD_LABEL} data-prod className="flex shrink-0">
              <Pill tone="prod">prod</Pill>
              <span id={prodId} className="sr-only">
                {PROD_LABEL}
              </span>
            </span>
          )}
          {mark && (
            <span
              data-tip={mark.label}
              data-mark={activity}
              className="flex size-3 shrink-0 items-center justify-center"
            >
              {mark.icon(markId)}
            </span>
          )}
        </button>
      )}
      <span
        className={cx(
          "flex shrink-0 items-center pr-1",
          selected
            ? "opacity-100"
            : "opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 has-[[aria-expanded=true]]:opacity-100 pointer-coarse:opacity-100",
        )}
      >
        <IconButton
          size="sm"
          tabIndex={selected ? 0 : -1}
          className={TAB_BUTTON}
          label={`More actions for ${name}`}
          icon={<MoreVertical />}
          {...menu.buttonProps}
        />
        {!tab.pinned && (
          <IconButton
            size="sm"
            tabIndex={selected ? 0 : -1}
            className={TAB_BUTTON}
            label={`Close ${name}`}
            icon={<Close />}
            {...(closeChord ? { kbd: closeChord } : {})}
            onClick={() => shell.tabs.requestCloseTab(tab.id)}
          />
        )}
      </span>
      {menu.at && (
        <Menu
          x={menu.at.x}
          y={menu.at.y}
          label={copyOpen ? "Copy Path/Reference" : `Actions for ${name}`}
          items={tabActions(shell, keymap, tab, maximized, onRename, menuAgent, cancelUnavailable, {
            copyOpen,
            onCopy: setCopyOpen,
            onRenamePane: () => setRenamingPane(tab.focused),
          })}
          onClose={(refocus) => {
            setCopyOpen(false);
            menu.close(refocus);
          }}
          opener={menu.at.opener}
        />
      )}
      {renamingPane !== undefined && (
        <PaneRenameDialog
          initial={
            workspace.paneName(renamingPane) ?? workspace.terminal(renamingPane)?.title ?? ""
          }
          where={`In ${name}`}
          onSave={(given) => workspace.renamePane(renamingPane, given)}
          onClose={() => {
            setRenamingPane(undefined);
            shell.focusActivePane();
          }}
        />
      )}
    </div>
  );
}

/** A pushpin, for a pinned tab. */
function PinMark() {
  return (
    <svg
      role="img"
      aria-label="Pinned"
      viewBox="0 0 16 16"
      width="12"
      height="12"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
    >
      <path d="M6 2h4l-.5 4 2.5 2.5H4L6.5 6 6 2ZM8 8.5V14" strokeLinejoin="round" />
    </svg>
  );
}

/** The id a file tab answers to in the strip's arrow-key order. */
const fileTabId = (path: string) => `file:${path}`;

/**
 * One of the project's files as a tab after its terminal tabs. Selecting it
 * puts the file over the work area; closing it closes the file, asking first
 * when it has unsaved edits. A preview's name is in italics: the next file
 * opened takes its place, unless it is edited or double-clicked to keep it.
 */
function FileTab({
  file,
  files,
  onKeyDown,
}: {
  file: FileTabView;
  files: FileTabsView;
  onKeyDown: (event: KeyboardEvent<HTMLElement>) => void;
}) {
  const name = file.path.split("/").at(-1) || file.path;
  const label =
    name + ", file" + (file.dirty ? ", unsaved changes" : file.preview ? ", preview" : "");
  const preview = file.preview && !file.dirty;
  return (
    <div
      role="presentation"
      data-tab-wrap={fileTabId(file.path)}
      data-selected={file.selected}
      className={cx(
        "group relative flex h-full max-w-[220px] min-w-0 shrink-0 items-center rounded-md transition-colors",
        file.selected
          ? "bg-surface-3 font-medium text-foreground"
          : "text-muted hover:bg-hover hover:text-foreground",
      )}
    >
      <button
        type="button"
        role="tab"
        data-tab-id={fileTabId(file.path)}
        data-file-tab={file.path}
        aria-selected={file.selected}
        aria-label={label}
        tabIndex={file.selected ? 0 : -1}
        data-tip={file.path}
        className="flex h-full min-w-0 flex-1 items-center gap-1.5 pr-1 pl-2 outline-none focus-visible:ring-2 focus-visible:ring-focus-border focus-visible:ring-inset"
        onClick={() => files.onShow(file.path)}
        onDoubleClick={() => files.onKeep(file.path)}
        onKeyDown={(event) => {
          if (event.key === "Enter" || event.key === " ") {
            event.preventDefault();
            files.onShow(file.path);
          } else {
            onKeyDown(event);
          }
        }}
      >
        <File className={cx("size-3.5 shrink-0", file.selected ? "text-muted" : "text-faint")} />
        {/* Italics lean past the box; the padding keeps the last letter whole. */}
        <span className={cx("min-w-0 flex-1 truncate", preview && "pr-0.5 italic")}>{name}</span>
        {file.dirty && (
          <span aria-hidden="true" className="size-1.5 shrink-0 rounded-full bg-current" />
        )}
      </button>
      <span
        className={cx(
          "flex shrink-0 items-center pr-1",
          file.selected || file.dirty
            ? "opacity-100"
            : "opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 pointer-coarse:opacity-100",
        )}
      >
        <IconButton
          size="sm"
          tabIndex={file.selected ? 0 : -1}
          className={TAB_BUTTON}
          label={file.dirty ? `Close ${name}, unsaved changes` : `Close ${name}`}
          icon={<Close />}
          onClick={() => files.onClose(file.path)}
        />
      </span>
    </div>
  );
}

/**
 * What names a tab's shell for its icon: the program a local pane picked,
 * else the tab's name, which follows the terminal's title (`pwsh` for the
 * default PowerShell on Windows).
 */
function shellName(spec: SessionSpec | undefined, name: string): string {
  return spec?.kind === "local" && spec.shell ? spec.shell : name;
}
