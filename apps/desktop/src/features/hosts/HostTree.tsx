// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Hosts region's tree (spec 7.4, 7.5): This computer and the saved
// hosts, their projects under a faint guide, and a project's tabs under
// the project. A click on a host shows or hides its projects; a click on
// a project selects it; only a project's chevron shows or hides its tabs.
// Opening or closing a branch closes no tab and no session.
//
// The rows are one flat list of treeitems with their level, place and set
// size, so the tree reads as a tree and a virtual list can drop the rows
// out of view: above 500 visible rows only the rows in view, plus a few,
// are in the DOM. One row takes focus (roving tabindex); Up, Down, Left,
// Right, Home and End move it, Enter and Space act on it.

import {
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
  useEffect,
  useId,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { flushSync } from "react-dom";

import { IconButton } from "@/design/Button.tsx";
import { cx } from "@/design/cx.ts";
import { describedBy } from "@/design/reason.tsx";
import {
  ChevronRight,
  Folder,
  FolderPlus,
  HerdrMark,
  Layers,
  LinuxMark,
  MacMark,
  More,
  Plus,
  Server,
  TerminalMark,
  WindowsMark,
} from "@/design/icons.tsx";
import { type MenuEntry, Menu, useMenu } from "@/design/Menu.tsx";
import { Pill } from "@/design/Pill.tsx";
import type { ProjectView } from "@/ipc/index.ts";
import type { LocalOs } from "@/app/shell.ts";

import {
  type HostNode,
  type Row,
  type TabRef,
  firstVisible,
  indexTree,
  keyAction,
  rowOffsets,
  treeRows,
} from "./host-tree.ts";
import type { TreeState } from "./tree-state.ts";

/** Above this many visible rows only the rows in view are in the DOM. */
export const VIRTUAL_AT = 500;
/** Rows kept above and below the view, so a fast scroll shows no gap. */
const OVERSCAN = 10;
/** The view's height before it is measured. */
const FALLBACK_HEIGHT = 800;

/** Why Add project is unavailable until the project dialog exists. */
export const NO_ADD_PROJECT = "The project dialog arrives with M2-08";

/** A tab's title as its terminal keeps it. */
export interface TitleSource {
  subscribe: (listener: () => void) => () => void;
  readonly title: string;
  readonly defaultTitle: string;
}

export interface HostTreeProps {
  hosts: readonly HostNode[];
  projects: readonly ProjectView[];
  tabs: readonly TabRef[];
  tree: TreeState;
  /** Tabs that hold a tmux pane. */
  tmuxTabs?: ReadonlySet<string>;
  activeTab: string | undefined;
  selectedProject: string | undefined;
  localOs: LocalOs;
  titleOf: (tabId: string) => TitleSource | undefined;
  onSelectProject: (project: ProjectView) => void;
  onActivateTab: (tabId: string) => void;
  onNewTerminal: (project: ProjectView) => void;
  hostMenu: (host: HostNode) => readonly MenuEntry[];
}

const NO_TMUX: ReadonlySet<string> = new Set();

export function HostTree({
  hosts,
  projects,
  tabs,
  tree,
  tmuxTabs = NO_TMUX,
  activeTab,
  selectedProject,
  localOs,
  titleOf,
  onSelectProject,
  onActivateTab,
  onNewTerminal,
  hostMenu,
}: HostTreeProps) {
  const open = useSyncExternalStore(tree.subscribe, tree.getSnapshot);
  const index = useMemo(() => indexTree(projects, tabs), [projects, tabs]);
  const rows = useMemo(
    () => treeRows(hosts, index, (key) => open.isOpen(key), tmuxTabs),
    [hosts, index, open, tmuxTabs],
  );
  const box = useRef<HTMLDivElement>(null);
  const [view, setView] = useState({ top: 0, height: 0 });
  const [focusKey, setFocusKey] = useState<string | undefined>();

  // A coarse pointer makes every row taller; the virtual list must know.
  const [coarse] = useState(() => window.matchMedia?.("(pointer: coarse)").matches ?? false);
  const virtual = rows.length > VIRTUAL_AT;
  const offsets = useMemo(() => (virtual ? rowOffsets(rows, coarse) : []), [rows, virtual, coarse]);
  let start = 0;
  let end = rows.length;
  if (virtual) {
    const height = view.height || FALLBACK_HEIGHT;
    start = Math.max(0, firstVisible(offsets, view.top) - OVERSCAN);
    end = Math.min(rows.length, firstVisible(offsets, view.top + height) + 1 + OVERSCAN);
  }

  // The row that holds the tab stop: the focused one, else the first.
  const focusAt = Math.max(
    0,
    rows.findIndex((row) => row.key === focusKey),
  );

  useEffect(() => {
    const el = box.current;
    if (!el) return undefined;
    const measure = () => setView({ top: el.scrollTop, height: el.clientHeight });
    measure();
    const observer = new ResizeObserver(measure);
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  // What the last render drew, for the handlers that run after a change.
  const drawn = useRef({ rows, offsets });
  useLayoutEffect(() => {
    drawn.current = { rows, offsets };
  });

  /**
   * Makes `key` the tab stop, brings its row into view and, when asked,
   * focuses it. A virtual list renders the row first: it scrolls to the
   * row's offset and renders before it looks for the row.
   */
  const bringIntoView = (key: string, focus: boolean) => {
    // Renders any change of the tree first, such as the branches a reveal opened.
    flushSync(() => setFocusKey(key));
    const el = box.current;
    if (!el) return;
    const find = () => el.querySelector<HTMLElement>(`[data-key="${CSS.escape(key)}"]`);
    let node = find();
    if (!node) {
      const at = drawn.current.rows.findIndex((row) => row.key === key);
      const top = drawn.current.offsets[at];
      if (at < 0 || top === undefined) return;
      el.scrollTop = Math.max(0, top - el.clientHeight / 2);
      flushSync(() => setView({ top: el.scrollTop, height: el.clientHeight }));
      node = find();
    }
    node?.scrollIntoView?.({ block: "nearest" });
    if (focus) node?.focus();
  };

  // A reveal asks for a tab's row; the branches it opened render first.
  useEffect(() => tree.onReveal((tabId) => bringIntoView(`t:${tabId}`, false)));

  const moveTo = (at: number) => {
    const row = rows[at];
    if (row) bringIntoView(row.key, true);
  };

  const activate = (row: Row) => {
    switch (row.kind) {
      case "host":
        tree.toggle(row.key);
        return;
      case "project":
        onSelectProject(row.project);
        return;
      case "tab":
        onActivateTab(row.tab.id);
        return;
      case "newTerminal":
        onNewTerminal(row.project);
        return;
      case "addProject":
        return;
    }
  };

  const onKeyDown = (event: KeyboardEvent<HTMLElement>) => {
    if (event.defaultPrevented || event.altKey || event.ctrlKey || event.metaKey) return;
    // Keys on a row's buttons stay with the buttons.
    if (event.target !== event.currentTarget) return;
    const at = rows.findIndex((row) => row.key === event.currentTarget.dataset["key"]);
    const action = keyAction(rows, at, event.key);
    if (!action) return;
    event.preventDefault();
    const row = rows[action.index];
    if (!row) return;
    if (action.kind === "focus") moveTo(action.index);
    else if (action.kind === "toggle") tree.toggle(row.key);
    else activate(row);
  };

  const items: ReactNode[] = [];
  for (let i = start; i < end; i++) {
    const row = rows[i];
    if (!row) continue;
    const common = {
      row,
      focusable: i === focusAt,
      onFocus: () => setFocusKey(row.key),
      onKeyDown,
    };
    switch (row.kind) {
      case "host":
        items.push(
          <HostRow
            key={row.key}
            {...common}
            row={row}
            localOs={localOs}
            menu={hostMenu}
            onToggle={() => tree.toggle(row.key)}
          />,
        );
        break;
      case "project":
        items.push(
          <ProjectRow
            key={row.key}
            {...common}
            row={row}
            selected={row.project.id === selectedProject}
            onSelect={() => onSelectProject(row.project)}
            onToggle={() => tree.toggle(row.key)}
          />,
        );
        break;
      case "tab":
        items.push(
          <TabRow
            key={row.key}
            {...common}
            row={row}
            active={row.tab.id === activeTab}
            source={titleOf(row.tab.id)}
            onActivate={() => onActivateTab(row.tab.id)}
          />,
        );
        break;
      case "addProject":
        items.push(
          <Item key={row.key} {...common} label="Add project" disabledReason={NO_ADD_PROJECT}>
            <FolderPlus className="shrink-0" />
            <span className="truncate">Add project</span>
          </Item>,
        );
        break;
      case "newTerminal":
        items.push(
          <Item key={row.key} {...common} label="New terminal" onActivate={() => activate(row)}>
            <Plus className="shrink-0" />
            <span className="truncate">New terminal</span>
          </Item>,
        );
        break;
    }
  }

  const total = virtual ? (offsets[rows.length] ?? 0) : undefined;
  return (
    <div
      ref={box}
      className="min-h-0 flex-1 overflow-y-auto px-1.5 pb-3"
      onScroll={(event) => {
        if (!virtual) return;
        const el = event.currentTarget;
        setView({ top: el.scrollTop, height: el.clientHeight });
      }}
    >
      <div
        role="tree"
        aria-label="Hosts and projects"
        tabIndex={-1}
        data-virtual={virtual || undefined}
        className="flex flex-col outline-none"
        style={
          total === undefined
            ? undefined
            : { height: total, paddingTop: offsets[start] ?? 0, boxSizing: "border-box" }
        }
      >
        {items}
      </div>
    </div>
  );
}

/** Right-click and the menu keys of a row with a menu. */
interface MenuTrigger {
  "aria-haspopup": "menu";
  onContextMenu: (event: MouseEvent<HTMLElement>) => void;
  onKeyDown: (event: KeyboardEvent<HTMLElement>) => void;
}

interface RowProps {
  focusable: boolean;
  onFocus: () => void;
  onKeyDown: (event: KeyboardEvent<HTMLElement>) => void;
}

interface ItemProps extends RowProps {
  row: Row;
  label: string;
  description?: string | undefined;
  onActivate?: () => void;
  disabledReason?: string;
  expanded?: boolean;
  selected?: boolean;
  className?: string;
  menu?: MenuTrigger;
  children: ReactNode;
}

/** One treeitem: its indent, the guides of its parents, and its content. */
function Item({
  row,
  focusable,
  onFocus,
  onKeyDown,
  label,
  description,
  onActivate,
  disabledReason,
  expanded,
  selected,
  className,
  menu,
  children,
}: ItemProps) {
  const reasonId = useId();
  // Kept equal to rowHeight in host-tree.ts, which the virtual list sums.
  const height = row.level === 1 ? "h-8" : row.level === 2 ? "h-[30px]" : "h-7";
  return (
    <div
      role="treeitem"
      data-key={row.key}
      aria-level={row.level}
      aria-posinset={row.pos}
      aria-setsize={row.size}
      aria-label={label}
      aria-describedby={describedBy(description, disabledReason && reasonId)}
      aria-expanded={expanded}
      aria-selected={selected}
      aria-disabled={disabledReason ? true : undefined}
      data-reason={disabledReason}
      tabIndex={focusable ? 0 : -1}
      onFocus={(event) => {
        if (event.target === event.currentTarget) onFocus();
      }}
      onClick={onActivate}
      aria-haspopup={menu?.["aria-haspopup"]}
      onContextMenu={menu?.onContextMenu}
      onKeyDown={(event) => {
        menu?.onKeyDown(event);
        onKeyDown(event);
      }}
      className={cx(
        "group relative flex shrink-0 cursor-default items-center gap-1.5 rounded-md pr-1 text-[13px] outline-none select-none",
        "hover:bg-hover focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus-border",
        selected && "bg-select",
        disabledReason && "text-faint",
        height,
        "pointer-coarse:h-11",
        className,
      )}
      style={{ paddingLeft: 6 + (row.level - 1) * 16 }}
    >
      {row.level > 1 && <Guide left={13} />}
      {row.level > 2 && <Guide left={29} />}
      {children}
      {disabledReason && (
        <span id={reasonId} className="tm-sr">
          {disabledReason}
        </span>
      )}
    </div>
  );
}

/** The faint line a branch's children hang from. */
function Guide({ left }: { left: number }) {
  return (
    <span
      aria-hidden="true"
      data-guide
      className="pointer-events-none absolute top-0 bottom-0 border-l border-line"
      style={{ left }}
    />
  );
}

/** Buttons at a row's end: shown on hover, on focus, with a menu open and on a coarse pointer. */
function RowActions({ children }: { children: ReactNode }) {
  return (
    <span
      data-row-actions
      className="ml-auto flex shrink-0 items-center opacity-0 group-focus-within:opacity-100 group-hover:opacity-100 has-[[aria-expanded=true]]:opacity-100 pointer-coarse:opacity-100"
    >
      {children}
    </span>
  );
}

function Chevron({ open }: { open: boolean }) {
  return (
    <ChevronRight
      size={12}
      className={cx("shrink-0 text-faint transition-transform", open && "rotate-90")}
    />
  );
}

function OsMark({ host, localOs }: { host: HostNode; localOs: LocalOs }) {
  const props = { className: "shrink-0 text-muted", "data-os": host.id === null ? localOs : "" };
  if (host.id !== null) return <Server {...props} />;
  if (localOs === "macOS") return <MacMark {...props} />;
  if (localOs === "Windows") return <WindowsMark {...props} />;
  return <LinuxMark {...props} />;
}

function HostRow({
  row,
  localOs,
  menu,
  onToggle,
  ...rest
}: RowProps & {
  row: Extract<Row, { kind: "host" }>;
  localOs: LocalOs;
  menu: (host: HostNode) => readonly MenuEntry[];
  onToggle: () => void;
}) {
  const { host } = row;
  const actions = useMenu();
  const label = host.label;
  // Inner buttons sit in the tab order only on the row that holds it.
  const inner = rest.focusable ? 0 : -1;
  return (
    <Item
      {...rest}
      row={row}
      label={label}
      expanded={row.open}
      onActivate={onToggle}
      menu={actions.triggerProps}
    >
      <Chevron open={row.open} />
      <OsMark host={host} localOs={localOs} />
      <span
        className="min-w-0 truncate font-medium text-text-2"
        data-tip={`${row.open ? "Hide" : "Show"} projects on ${label}`}
      >
        {label}
      </span>
      {host.guarded && (
        <Pill tone="prod" className="shrink-0">
          prod
        </Pill>
      )}
      <span
        aria-hidden="true"
        data-status="unknown"
        className="size-1.5 shrink-0 rounded-full bg-faint"
      />
      <RowActions>
        <IconButton
          size="sm"
          tabIndex={inner}
          label={`Add project on ${label}`}
          icon={<Plus />}
          disabled
          reason={NO_ADD_PROJECT}
          onClick={(event) => event.stopPropagation()}
        />
        <IconButton
          size="sm"
          tabIndex={inner}
          label={`More actions for ${label}`}
          icon={<More />}
          {...actions.buttonProps}
          onClick={(event) => {
            event.stopPropagation();
            actions.buttonProps.onClick(event);
          }}
        />
      </RowActions>
      {actions.at && (
        <Menu
          x={actions.at.x}
          y={actions.at.y}
          label={`Actions for ${label}`}
          items={menu(host)}
          onClose={actions.close}
          opener={actions.at.opener}
        />
      )}
    </Item>
  );
}

function ProjectRow({
  row,
  selected,
  onSelect,
  onToggle,
  ...rest
}: RowProps & {
  row: Extract<Row, { kind: "project" }>;
  selected: boolean;
  onSelect: () => void;
  onToggle: () => void;
}) {
  const { project } = row;
  const id = useId();
  // Markers say what a closed tab list holds; an open one shows it.
  const herdr = !row.open && project.origin.kind === "herdr";
  const tmux = !row.open && row.tmux;
  const inner = rest.focusable ? 0 : -1;
  return (
    <Item
      {...rest}
      row={row}
      label={project.name}
      description={describedBy(herdr && `${id}-herdr`, tmux && `${id}-tmux`)}
      expanded={row.open}
      selected={selected}
      onActivate={onSelect}
    >
      <button
        type="button"
        tabIndex={inner}
        aria-label={`${row.open ? "Hide" : "Show"} tabs in ${project.name}`}
        aria-expanded={row.open}
        onClick={(event) => {
          event.stopPropagation();
          onToggle();
        }}
        className="-ml-1 flex size-5 shrink-0 items-center justify-center rounded hover:bg-hover pointer-coarse:size-10"
      >
        <Chevron open={row.open} />
      </button>
      <Folder className="shrink-0 text-muted" />
      <span className="min-w-0 truncate text-foreground">{project.name}</span>
      {herdr && (
        <Marker id={`${id}-herdr`} kind="herdr" text={`From Herdr on ${row.host.label}`}>
          <HerdrMark size={12} />
        </Marker>
      )}
      {tmux && (
        <Marker id={`${id}-tmux`} kind="tmux" text="Has tmux tabs">
          <Layers size={12} />
        </Marker>
      )}
    </Item>
  );
}

/** A mark on a project row, with its words for the tooltip and for screen readers. */
function Marker({
  id,
  kind,
  text,
  children,
}: {
  id: string;
  kind: string;
  text: string;
  children: ReactNode;
}) {
  return (
    <span data-marker={kind} data-tip={text} className="flex shrink-0 text-faint">
      {children}
      <span id={id} className="tm-sr">
        {text}
      </span>
    </span>
  );
}

function TabRow({
  row,
  active,
  source,
  onActivate,
  ...rest
}: RowProps & {
  row: Extract<Row, { kind: "tab" }>;
  active: boolean;
  source: TitleSource | undefined;
  onActivate: () => void;
}) {
  const title = useSyncExternalStore(
    (listener) => source?.subscribe(listener) ?? (() => {}),
    () => source?.title ?? "",
  );
  const label = title || source?.defaultTitle || "Terminal";
  return (
    <Item
      {...rest}
      row={row}
      label={label}
      selected={active}
      onActivate={onActivate}
      className="text-muted"
    >
      <TerminalMark size={14} className="shrink-0" />
      <span
        data-tab-id={row.tab.id}
        className={cx("min-w-0 truncate", active && "text-foreground")}
      >
        {label}
      </span>
    </Item>
  );
}
