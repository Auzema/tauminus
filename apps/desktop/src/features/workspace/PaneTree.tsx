// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import {
  Group,
  useGroupRef,
  type Layout,
  type LayoutChangedMeta,
  Panel,
  Separator,
} from "react-resizable-panels";
import type { SessionSpec } from "@/ipc/index.ts";

import { IconButton } from "@/design/Button.tsx";
import { cx } from "@/design/cx.ts";
import { BroadcastIcon, Close, Maximize, Restore } from "@/design/icons.tsx";
import { type PaneAttention, mostUrgent } from "@/features/terminal/activity.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { TerminalView } from "@/features/terminal/TerminalView.tsx";

import { type Direction, type LayoutNode, type PaneId, minSpan, paneIds } from "./layout.ts";
import type { Broadcast } from "./broadcast.ts";
import { PaneSize } from "./PaneSize.tsx";
import { ShareBar } from "./ShareDialog.tsx";
import { sharesOf } from "./share.ts";
import type { Tab, Workspace } from "./workspace.ts";
import type { Workbench } from "@/app/workbench.ts";

interface PaneTreeProps {
  workspace: Workspace<TerminalController, SessionSpec>;
  tab: Tab;
  /** The panes that type together; without it none are marked. */
  broadcast?: Broadcast | undefined;
  /**
   * The focused pane fills the tab. The other panes stay mounted with their
   * sizes, inert and hidden, so every terminal keeps its session, screen and
   * grid, and the saved ratios do not change.
   */
  maximized?: boolean;
  onUnlockVault?: ((retry: () => void) => void) | undefined;
  onReview?: ((retry: () => void, host: string | undefined) => void) | undefined;
  /** Opens where the host's runtime is updated, for a core too old to use. */
  onFixRuntime?: ((host: string | undefined) => void) | undefined;
  /** Shows every pane again; offered while a maximised tab hides one that needs the user. */
  onRestore?: (() => void) | undefined;
  /** The pane's corner Maximize or Restore button: maximise this pane, or show them all. */
  onMaximize?: ((paneId: PaneId) => void) | undefined;
  /** The pane's corner Close button. */
  onClosePane?: ((paneId: PaneId) => void) | undefined;
  /** The window, for the share bar of a shared pane. */
  shell?: Workbench | undefined;
  /** The room the panes have, in px, each time it changes. */
  onSpace?: ((space: { width: number; height: number }) => void) | undefined;
  /** The folder of a pane's own project, which the paste question names. */
  projectOf?: ((paneId: PaneId) => string | undefined) | undefined;
  /** A view over the panes, such as an open file, hides them all. */
  covered?: boolean;
}

/** Whether a view covers the tab's panes: they keep running, out of sight. */
const Covered = createContext(false);

/** What a separator says it moves, by the direction of its split. */
export const SEPARATOR_LABEL = {
  row: "Resize panes side by side",
  column: "Resize panes top and bottom",
} as const;

/**
 * Renders one tab's layout: nested resizable groups with a terminal in each
 * leaf, every pane a rounded card and 4 px of space between cards. The
 * space resizes the panes and paints nothing, only the pointer changes.
 * Panes without focus are dimmed once the tab holds more than one, and
 * each of them shows Maximize and Close in its corner on hover.
 */
export function PaneTree({
  workspace,
  tab,
  broadcast,
  maximized = false,
  onUnlockVault,
  onReview,
  onFixRuntime,
  onRestore,
  onMaximize,
  onClosePane,
  shell,
  onSpace,
  projectOf,
  covered = false,
}: PaneTreeProps) {
  const split = tab.root.kind === "split";
  const filling = maximized && split ? tab.focused : undefined;
  const container = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const element = container.current;
    if (!element || !onSpace) return undefined;
    const observer = new ResizeObserver(([entry]) => {
      if (entry) onSpace({ width: entry.contentRect.width, height: entry.contentRect.height });
    });
    observer.observe(element);
    return () => observer.disconnect();
  }, [onSpace]);
  return (
    <div
      ref={container}
      data-split-root
      data-maximized={filling !== undefined}
      className="relative h-full w-full overflow-hidden rounded-[var(--tm-workspace-radius)]"
    >
      <Covered value={covered}>
        <Node
          workspace={workspace}
          tab={tab}
          node={tab.root}
          filling={filling}
          onMaximize={onMaximize}
          onClosePane={onClosePane}
          shell={shell}
          broadcast={broadcast}
          onUnlockVault={onUnlockVault}
          onReview={onReview}
          onFixRuntime={onFixRuntime}
          projectOf={projectOf}
        />
      </Covered>
      {filling !== undefined && (
        <HiddenMark
          workspace={workspace}
          hidden={paneIds(tab.root).filter((id) => id !== filling)}
          onRestore={onRestore}
        />
      )}
    </div>
  );
}

/** What the hidden panes of a maximised tab ask for, by how urgent it is. */
const HIDDEN_TONE: Record<Exclude<PaneAttention, "idle">, string> = {
  unread: "border-line bg-surface-3 text-foreground",
  waiting: "border-warn-line bg-warn-bg text-foreground",
  error: "border-danger-line bg-danger-bg text-foreground",
};

function isActivity(value: string): value is PaneAttention {
  return value === "idle" || value === "unread" || value === "waiting" || value === "error";
}

/** "1 hidden pane needs you", or "New output in 2 hidden panes". */
export function hiddenLabel(activity: Exclude<PaneAttention, "idle">, count: number): string {
  const panes = `${String(count)} hidden pane${count === 1 ? "" : "s"}`;
  if (activity === "unread") return `New output in ${panes}`;
  return `${panes} ${count === 1 ? "needs" : "need"} you`;
}

/**
 * The most urgent mark of the panes a maximised tab hides, on the pane that
 * fills it: the tab's own mark is not drawn while the tab is selected.
 * Pressing it shows every pane. O(h) per change, h hidden panes.
 */
function HiddenMark({
  workspace,
  hidden,
  onRestore,
}: {
  workspace: Workspace<TerminalController, SessionSpec>;
  hidden: PaneId[];
  onRestore: (() => void) | undefined;
}) {
  const key = hidden.join(",");
  const subscribe = useCallback(
    (listener: () => void) => {
      const stops = key
        .split(",")
        .map((id) => workspace.terminal(id)?.subscribe(listener) ?? (() => {}));
      return () => {
        for (const stop of stops) stop();
      };
    },
    [workspace, key],
  );
  // A string snapshot: it compares equal while nothing changed.
  const activities = useSyncExternalStore(subscribe, () =>
    key
      .split(",")
      .map((id) => workspace.terminal(id)?.getActivity() ?? "idle")
      .join(","),
  );
  const list = activities.split(",").filter(isActivity);
  const most = mostUrgent(list);
  if (most === "idle") return null;
  const count = list.filter((activity) =>
    most === "unread" ? activity !== "idle" : activity === "waiting" || activity === "error",
  ).length;
  const badge = cx(
    "tm-pane-badge tm-pane-badge-lined absolute top-2 left-1/2 z-20 -translate-x-1/2",
    HIDDEN_TONE[most],
  );
  const label = hiddenLabel(most, count);
  return onRestore ? (
    <button
      type="button"
      data-hidden-mark={most}
      data-block-obstacle
      data-tip="Restore panes"
      className={badge}
      onClick={onRestore}
    >
      {label}
    </button>
  ) : (
    <output data-hidden-mark={most} data-block-obstacle className={badge}>
      {label}
    </output>
  );
}

type NodeProps = Omit<PaneTreeProps, "maximized" | "onRestore" | "onSpace"> & {
  node: LayoutNode;
  /** The pane that fills the tab, when one is maximised. */
  filling: PaneId | undefined;
};

function Node({
  workspace,
  tab,
  node,
  filling,
  onMaximize,
  onClosePane,
  shell,
  broadcast,
  onUnlockVault,
  onReview,
  onFixRuntime,
  projectOf,
}: NodeProps) {
  if (node.kind === "pane") {
    return (
      <TerminalPane
        workspace={workspace}
        paneId={node.id}
        tabId={tab.id}
        tabName={tab.name}
        focused={tab.focused === node.id}
        split={tab.root.kind !== "pane"}
        filling={filling}
        onMaximize={onMaximize}
        onClosePane={onClosePane}
        shell={shell}
        broadcast={broadcast}
        onUnlockVault={onUnlockVault}
        onReview={onReview}
        onFixRuntime={onFixRuntime}
        projectOf={projectOf}
      />
    );
  }
  // Only what the user does is kept: a window too small for the minimum
  // sizes, or a group mounting, reflows the panes but leaves the ratios.
  const onLayoutChanged = (layout: Layout, meta: LayoutChangedMeta) => {
    if (!meta.isUserInteraction) return;
    const sizes = node.children.map((child) => layout[child.id] ?? 0);
    workspace.resize(tab.id, node.id, sizes);
  };
  const hidden = filling !== undefined;
  return (
    <SplitGroup
      // A new child set remounts the group so it picks up the tree's sizes.
      key={node.children.map((child) => child.id).join(",")}
      workspace={workspace}
      tab={tab}
      node={node}
      filling={filling}
      onMaximize={onMaximize}
      onClosePane={onClosePane}
      shell={shell}
      broadcast={broadcast}
      onUnlockVault={onUnlockVault}
      onReview={onReview}
      onFixRuntime={onFixRuntime}
      projectOf={projectOf}
      hidden={hidden}
      onLayoutChanged={onLayoutChanged}
    />
  );
}

/**
 * The percentage each panel keeps when the group has no room for the pixel
 * minimums: the separators still report and move by honest values.
 */
export function fallbackMinimum(children: number): string {
  return `${String(Math.min(8, 50 / children))}%`;
}

function SplitGroup({
  workspace,
  tab,
  node,
  filling,
  onMaximize,
  onClosePane,
  shell,
  broadcast,
  onUnlockVault,
  onReview,
  onFixRuntime,
  projectOf,
  hidden,
  onLayoutChanged,
}: NodeProps & {
  node: LayoutNode & { kind: "split" };
  hidden: boolean;
  onLayoutChanged: (layout: Layout, meta: LayoutChangedMeta) => void;
}) {
  const element = useRef<HTMLDivElement | null>(null);
  const room = useRoom(element, node.direction, minSpan(node, node.direction));
  const group = useGroupRef();
  useLayoutEffect(() => {
    if (group.current) {
      const sizes = Object.fromEntries(
        node.children.map((child, index) => [child.id, node.sizes[index] ?? 0]),
      );
      group.current.setLayout(sizes);
    }
  }, [group, node.sizes, node.children]);
  return (
    <Group
      elementRef={element}
      groupRef={group}
      id={node.id}
      orientation={node.direction === "row" ? "horizontal" : "vertical"}
      onLayoutChanged={onLayoutChanged}
      className="h-full w-full"
    >
      {node.children.map((child, index) => (
        <ChildPanel
          key={child.id}
          index={index}
          label={SEPARATOR_LABEL[node.direction]}
          hidden={hidden}
        >
          <Panel
            id={child.id}
            defaultSize={`${node.sizes[index] ?? 0}%`}
            // Pixels: 260 per pane side by side, 120 stacked, summed through
            // nested splits; a percentage when the group is smaller than that.
            minSize={room ? minSpan(child, node.direction) : fallbackMinimum(node.children.length)}
          >
            <Node
              workspace={workspace}
              tab={tab}
              node={child}
              filling={filling}
              onMaximize={onMaximize}
              onClosePane={onClosePane}
              shell={shell}
              broadcast={broadcast}
              onUnlockVault={onUnlockVault}
              onReview={onReview}
              onFixRuntime={onFixRuntime}
              projectOf={projectOf}
            />
          </Panel>
        </ChildPanel>
      ))}
    </Group>
  );
}

/**
 * Whether `element` has `need` px along `direction`. Only a change of the
 * answer renders again, so a drag that keeps the room costs nothing.
 */
function useRoom(
  element: React.RefObject<HTMLDivElement | null>,
  direction: Direction,
  need: number,
): boolean {
  const [room, setRoom] = useState(true);
  useEffect(() => {
    const target = element.current;
    if (!target) return undefined;
    let frame = 0;
    const observer = new ResizeObserver(([entry]) => {
      if (!entry) return;
      const span = direction === "row" ? entry.contentRect.width : entry.contentRect.height;
      // A group not laid out yet has no size to judge. The answer lands in
      // the next frame: new minimums move the panels, and a move inside this
      // callback would be a resize the observer cannot deliver.
      cancelAnimationFrame(frame);
      if (span > 0) frame = requestAnimationFrame(() => setRoom(span >= need));
    });
    observer.observe(target);
    return () => {
      observer.disconnect();
      cancelAnimationFrame(frame);
    };
  }, [element, direction, need]);
  return room;
}

/**
 * A separator before every panel but the first: 4 px of space between two
 * pane cards that paints nothing on hover, focus or drag; only the pointer
 * changes. Fragments keep panels direct children of the group. While a
 * pane is maximised the separators neither move nor take focus.
 */
function ChildPanel({
  index,
  label,
  hidden,
  children,
}: {
  index: number;
  label: string;
  hidden: boolean;
  children: React.ReactNode;
}) {
  const previous = useRef<HTMLElement | null>(null);
  // The splitter only captures and blurs after movement. A click or immediate
  // cancellation leaves focus on the separator instead of the document body.
  function finishPointer({ currentTarget }: { currentTarget: HTMLElement }) {
    const target = previous.current;
    previous.current = null;
    if (document.activeElement === currentTarget || document.activeElement === document.body)
      target?.focus({ preventScroll: true });
  }
  return (
    <>
      {index > 0 && (
        <Separator
          className={cx(
            "pane-gap relative z-[5] shrink-0 bg-transparent outline-none",
            "aria-[orientation=vertical]:w-1 aria-[orientation=vertical]:cursor-col-resize",
            "aria-[orientation=horizontal]:h-1 aria-[orientation=horizontal]:cursor-row-resize",
            "data-[separator=disabled]:pointer-events-none",
            hidden && "invisible",
          )}
          aria-label={label}
          onFocusCapture={({ relatedTarget }) => {
            previous.current =
              relatedTarget instanceof HTMLElement && relatedTarget.closest("[data-pane-id]")
                ? relatedTarget
                : null;
          }}
          onPointerUp={finishPointer}
          onPointerCancel={finishPointer}
          onLostPointerCapture={finishPointer}
          disabled={hidden}
          inert={hidden}
        />
      )}
      {children}
    </>
  );
}

function TerminalPane({
  workspace,
  paneId,
  tabId,
  tabName,
  focused,
  split,
  filling,
  onMaximize,
  onClosePane,
  shell,
  broadcast,
  onUnlockVault,
  onReview,
  onFixRuntime,
  projectOf,
}: {
  workspace: Workspace<TerminalController, SessionSpec>;
  paneId: PaneId;
  onMaximize: ((paneId: PaneId) => void) | undefined;
  onClosePane: ((paneId: PaneId) => void) | undefined;
  shell: Workbench | undefined;
  tabId: string;
  tabName: string | undefined;
  focused: boolean;
  /** Whether the tab holds more than this pane; only then are panes dimmed. */
  split: boolean;
  filling: PaneId | undefined;
  broadcast: Broadcast | undefined;
  onUnlockVault: ((retry: () => void) => void) | undefined;
  onReview: ((retry: () => void, host: string | undefined) => void) | undefined;
  onFixRuntime: ((host: string | undefined) => void) | undefined;
  projectOf: ((paneId: PaneId) => string | undefined) | undefined;
}) {
  const controller = workspace.terminal(paneId);
  const paneName = useSyncExternalStore(workspace.subscribe, () => workspace.paneName(paneId));
  const shares = shell ? sharesOf(shell) : undefined;
  const sharePreview = useSyncExternalStore(
    shares?.subscribe ?? noSubscribe,
    () => shares?.get(paneId)?.active === true,
  );
  const title = useSyncExternalStore(
    (listener) => controller?.subscribe(listener) ?? (() => {}),
    () => controller?.title ?? "",
  );

  const prod = useSyncExternalStore(
    (listener) => controller?.subscribeProd(listener) ?? (() => {}),
    () => controller?.prod ?? false,
  );

  const broadcasting = useSyncExternalStore(
    broadcast?.subscribe ?? noSubscribe,
    () => broadcast?.has(paneId) ?? false,
  );

  const pane = useRef<HTMLElement>(null);
  useEffect(() => {
    if (focused && !pane.current?.contains(document.activeElement)) controller?.focus();
  }, [focused, controller]);

  const fills = filling === paneId;
  const hidden = filling !== undefined && !fills;
  const covered = useContext(Covered);
  // Out of sight, under another pane that fills the tab or a view over them all.
  const unseen = hidden || covered;
  useEffect(() => {
    controller?.setUnseen(unseen);
  }, [controller, unseen]);

  if (!controller) {
    return null;
  }
  return (
    <section
      ref={pane}
      aria-label={paneName || title || "Terminal"}
      data-pane-id={paneId}
      data-focused={focused}
      data-prod-host={prod}
      data-broadcast={broadcasting}
      data-maximized={fills}
      data-share-preview={sharePreview}
      inert={hidden}
      className={cx(
        // The root clips the outer perimeter, including nested splits.
        "group/pane flex min-h-0 min-w-0 flex-col overflow-hidden bg-terminal",
        split && !fills
          ? "rounded-[var(--tm-split-radius)]"
          : "rounded-[var(--tm-workspace-radius)]",
        // The containing block is the tab's container: the groups between are static.
        fills ? "absolute inset-0 z-10" : "relative h-full",
        hidden && "invisible",
        split && !focused && !fills && "pane-dim",
        broadcasting && "[container:pane_/size]",
        // Outline the pane whose sharing options are being previewed.
        sharePreview &&
          "after:pointer-events-none after:absolute after:inset-0 after:z-[3] after:rounded-[inherit] after:border after:border-[var(--tm-share)]",
      )}
      onPointerDown={() => workspace.focusPane(paneId)}
      onFocusCapture={() => {
        if (!focused) workspace.focusPane(paneId, { focusTerminal: false });
      }}
    >
      {shell && <ShareBar shell={shell} tabId={tabId} paneId={paneId} />}
      {broadcasting && (
        <span
          data-testid="broadcast-badge"
          data-block-obstacle
          className={cx(
            "tm-pane-badge pointer-events-none absolute z-10 bg-warn-bg whitespace-nowrap text-warn",
            !fills && "broadcast-live",
            // Leave the controls' row clear. In a narrow split the badge
            // fits below REC instead of beside it.
            split && (onMaximize || onClosePane)
              ? cx(
                  sharePreview ? "top-16 pointer-coarse:top-20" : "top-9 pointer-coarse:top-13",
                  "right-16 @max-[12rem]/pane:right-1 @max-[12rem]/pane:mt-6",
                )
              : "top-2 right-3",
          )}
        >
          {/* The panes it types to are hidden, so it types to none. */}
          {fills ? (
            "Broadcast paused"
          ) : (
            <>
              <span className="tm-broadcast-label @max-[11.5rem]/pane:sr-only">Broadcast</span>
              <BroadcastIcon className="tm-broadcast-icon hidden @max-[11.5rem]/pane:block" />
            </>
          )}
        </span>
      )}
      <TerminalView
        controller={controller}
        localWindows={shell?.localOs === "Windows"}
        className="min-h-0 flex-1"
        {...(onUnlockVault ? { onUnlockVault } : {})}
        {...(onReview ? { onReview } : {})}
        {...(onFixRuntime ? { onFixRuntime } : {})}
        project={projectOf?.(paneId)}
        tab={tabName ?? (title || controller.defaultTitle || "Terminal")}
        onZoom={
          shell
            ? (direction) =>
                shell.commands.run(direction > 0 ? "terminal.zoomIn" : "terminal.zoomOut")
            : undefined
        }
      />
      <PaneSize terminal={controller.terminal} />
      {split && !hidden && (onMaximize || onClosePane) && (
        <PaneControls
          sharePreview={sharePreview}
          paneId={paneId}
          maximized={fills}
          onMaximize={onMaximize}
          onClosePane={onClosePane}
        />
      )}
    </section>
  );
}

const noSubscribe = (): (() => void) => () => {};

/**
 * Maximize (or Restore) and Close in a pane's top right corner, over the
 * terminal's own padding. Hover or focus in the pane shows them; a touch
 * screen always does. Only tabs of two or more panes have them.
 */
function PaneControls({
  sharePreview,
  paneId,
  maximized,
  onMaximize,
  onClosePane,
}: {
  /** Below the share bar, when the pane has one. */
  sharePreview: boolean;
  paneId: PaneId;
  maximized: boolean;
  onMaximize: ((paneId: PaneId) => void) | undefined;
  onClosePane: ((paneId: PaneId) => void) | undefined;
}) {
  return (
    <div
      data-pane-controls
      data-block-obstacle
      className={cx(
        sharePreview ? "top-8" : "top-1.5",
        "absolute right-1.5 z-20 flex gap-0.5 rounded-[var(--tm-radius-sm)] bg-terminal",
        "pointer-events-none opacity-0 transition-opacity motion-reduce:transition-none",
        "focus-within:pointer-events-auto focus-within:opacity-100",
        "group-hover/pane:pointer-events-auto group-hover/pane:opacity-100",
        "pointer-coarse:pointer-events-auto pointer-coarse:opacity-100",
      )}
      // The press is the button's, not a click that focuses the terminal first.
      onPointerDown={(event) => event.stopPropagation()}
    >
      {onMaximize && (
        <IconButton
          size="sm"
          label={maximized ? "Restore panes" : "Maximize pane"}
          icon={maximized ? <Restore /> : <Maximize />}
          onClick={() => onMaximize(paneId)}
        />
      )}
      {onClosePane && (
        <IconButton
          size="sm"
          label="Close pane"
          icon={<Close />}
          onClick={() => onClosePane(paneId)}
        />
      )}
    </div>
  );
}
