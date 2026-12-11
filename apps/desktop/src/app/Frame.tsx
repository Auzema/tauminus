// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { createPortal } from "react-dom";
import {
  Activity,
  type CSSProperties,
  type ReactNode,
  createContext,
  use,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
} from "react";

import { Button, IconButton } from "@/design/Button.tsx";
import { cx } from "@/design/cx.ts";
import { type MenuEntry, Menu, useMenu } from "@/design/Menu.tsx";
import { Connected, GitBranch, PanelLeft, PanelRight, Search } from "@/design/icons.tsx";
import { Sheet } from "@/design/Sheet.tsx";
import { type Platform, detectPlatform } from "@/features/keymap/keymap.ts";

import {
  RAIL_WIDTH,
  type SidebarLayout,
  clampWidth,
  dragTo,
  keyTo,
  MAX_WIDTH,
  MIN_WIDTH,
} from "@/features/sidebar/sidebar-layout.ts";

import {
  type FrameMode,
  INSPECTOR_MAX,
  INSPECTOR_MIN,
  INSPECTOR_WIDTH,
  MAIN_MIN,
  type StatusHost,
  clampInspector,
  frameMode,
  inspectorKeyTo,
  statusText,
} from "./frame.ts";

/**
 * The header's search button sits at the header's centre, whatever the
 * controls on either side, as in the UI reference (tau.css `.td-palette-btn`).
 */
const PALETTE_CENTRE = "absolute top-1/2 left-1/2 -translate-x-1/2 -translate-y-1/2";

/** What the frame tells what sits in its sidebar slot. */
interface FrameApi {
  phone?: boolean;
  /** Host marks in a parked sidebar or covered rail do not need inventory reads. */
  hostMarksVisible?: boolean;
  /** Synchronous visibility for read-only Inspector consumers, including covered startup. */
  inspectorVisible?: boolean;
  mode: FrameMode;
  /** Closes the sidebar sheet of a narrow window, so the work area shows. A no-op when docked. */
  dismiss: () => void;
}

export const FrameContext = createContext<FrameApi>({ mode: "wide", dismiss: () => {} });

/** The frame around the caller: its layout mode, and a way to put its sheet away. */
export function useFrame(): FrameApi {
  return use(FrameContext);
}

/**
 * The status bar's left end: the machine, then the project's Git branch as
 * the reference shows it (`⑂ main`), or the project's name outside Git.
 */
export function StatusLocation({
  status,
  project,
  branch,
}: {
  status: StatusHost;
  project?: string | undefined;
  branch?: string | undefined;
}) {
  return (
    <span className="flex min-w-0 items-center gap-3">
      <span className="flex min-w-0 items-center gap-1.5">
        <Connected aria-hidden className="size-[11px] shrink-0" />
        <span className="truncate">{statusText(status)}</span>
      </span>
      {branch ? (
        <span className="flex min-w-0 items-center gap-1.5" data-tip={project}>
          <GitBranch aria-hidden className="size-[11px] shrink-0" />
          <span className="truncate">
            <span className="sr-only">Branch </span>
            {branch}
          </span>
        </span>
      ) : (
        project && <span className="truncate">{project}</span>
      )}
    </span>
  );
}

export interface FrameProps {
  onSidebarVisibilityChange?: (visible: boolean) => void;
  /** The tree's content. It reads `useFrame()` to put a narrow window's sheet away. */
  sidebar: ReactNode;
  /** The icon rail's content, docked in place of the tree, and always in a narrow window. */
  rail: ReactNode;
  /** The Inspector's content. Absent until the Inspector exists; its toggle then says why it is off. */
  inspector?: ReactNode;
  inspectorReason?: string;
  /** Temporarily covers the project Inspector, preserving its controls and drafts. */
  inspectorOverlay?: ReactNode;
  onCloseInspectorOverlay?: () => void;
  /** The docked Inspector's width, saved per device. The window may show it narrower. */
  inspectorWidth?: number;
  /** The user moved the Inspector's edge, by drag or key. */
  onInspectorWidthChange?: (width: number) => void;
  onInspectorVisibilityChange?: (visible: boolean) => void;
  /** Grows when something asks to see the Inspector, which then opens: docked, or as a sheet. */
  inspectorRequest?: number | undefined;
  /** The work area. */
  children: ReactNode;
  /** Shown between the header and the body, such as the update banner. */
  banner?: ReactNode;
  /**
   * Shown in place of the body (sidebar, work area and Inspector), such as
   * Start. The body stays mounted behind it, hidden, so nothing in it
   * closes or loses its state.
   */
  cover?: ReactNode;
  status: StatusHost;
  statusProject?: string | undefined;
  /** The Git branch of the status bar's project, shown in place of its name. */
  statusBranch?: string | undefined;
  /** Quiet controls or marks shown on the right of the status bar. */
  statusExtra?: ReactNode;
  /** The sidebar's form and the tree's width. A narrow window docks the rail and leaves this alone. */
  sidebarLayout: SidebarLayout;
  /** The user switched the form or moved the edge, by drag, key or the header's toggle. */
  onSidebarLayoutChange: (next: SidebarLayout) => void;
  /** Keeps the tree docked over the rail form, as Add host from the rail needs. */
  treeHeld?: boolean;
  /** The app menu's entries. An entry with no `run` is unavailable and shows its reason. */
  menu: readonly MenuEntry[];
  onSearch: () => void;
  /** The sidebar was dismissed. Return keyboard focus to the work area. */
  onDismiss?: () => void;
  /** Whether the narrow window's sidebar sheet is open. Held by the caller so a command can open it. */
  navSheet: boolean;
  onNavSheetChange: (open: boolean) => void;
  /** The layout mode, each time it changes. */
  onModeChange?: (mode: FrameMode) => void;
  shortcuts?: { sidebar?: string; palette?: string };
  /**
   * Window lifecycle buttons (Minimize, Maximize/Restore, Close): at the
   * right of the header, or at its left edge on macOS, where they are the
   * traffic lights.
   */
  windowControls?: ReactNode;
  /** The device's platform; read from the user agent when not given. */
  platform?: Platform;
}

/**
 * The window: a header, a body with a sidebar, the work area and an
 * Inspector, and a status bar. The body's own width decides the mode (see
 * `frameMode`): what does not fit beside the work area becomes a sheet over
 * it. The window has no native title bar: the header is its title bar, and
 * its empty space moves the window and maximises it on a double click
 * (`data-tauri-drag-region`, which Tauri honours only on the element pressed,
 * never through a button). O(1) per render.
 */
export function Frame({
  sidebar,
  rail,
  inspector,
  inspectorReason,
  inspectorOverlay,
  onCloseInspectorOverlay,
  inspectorWidth = INSPECTOR_WIDTH,
  onInspectorWidthChange,
  onInspectorVisibilityChange,
  inspectorRequest,
  children,
  banner,
  cover,
  status,
  statusProject,
  statusBranch,
  statusExtra,
  sidebarLayout,
  onSidebarLayoutChange,
  treeHeld = false,
  menu,
  onSearch,
  onDismiss,
  navSheet,
  onNavSheetChange,
  onSidebarVisibilityChange,
  onModeChange,
  shortcuts,
  windowControls,
  platform = detectPlatform(navigator.userAgent),
}: FrameProps) {
  const mac = platform === "mac";
  const body = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(0);
  useLayoutEffect(() => {
    const node = body.current;
    if (!node) return undefined;
    const measure = () => {
      if (node.clientWidth > 0) setWidth(node.clientWidth);
    };
    const watch = new ResizeObserver(measure);
    watch.observe(node);
    measure();
    return () => watch.disconnect();
  }, []);
  const mode = frameMode(width);
  // One element per slot for the life of the frame: the content renders into it
  // once, and the element moves between the dock and the sheet, so a change of
  // mode keeps the content's state (an open editor, a search, expanded groups).
  const [navHost] = useState(() => slotHost());
  const [inspectorHost] = useState(() => slotHost());
  const [editing, setEditing] = useState(false);
  useEffect(() => {
    const look = () => setEditing(navHost.querySelector("dialog[open]") !== null);
    const watch = new MutationObserver(look);
    watch.observe(navHost, {
      subtree: true,
      childList: true,
      attributes: true,
      attributeFilter: ["open"],
    });
    return () => watch.disconnect();
  }, [navHost]);
  // An editor open in the sidebar when the window turns narrow keeps showing, in the sheet.
  useLayoutEffect(() => {
    if (mode === "narrow" && navHost.querySelector("dialog[open]")) onNavSheetChange(true);
  }, [mode, navHost, onNavSheetChange]);

  const [inspectorOpen, setInspectorOpen] = useState(true);
  useEffect(() => {
    onModeChange?.(mode);
  }, [mode, onModeChange]);
  const [inspectorSheet, setInspectorSheet] = useState(false);
  // Each new request opens the Inspector once; the user may close it again.
  const [seenRequest, setSeenRequest] = useState(inspectorRequest);
  if (inspectorRequest !== seenRequest) {
    setSeenRequest(inspectorRequest);
    if (inspectorRequest !== undefined) {
      if (mode === "wide") setInspectorOpen(true);
      else setInspectorSheet(true);
    }
  }
  const overlayOpen = inspectorOverlay !== undefined;
  const hasInspector = inspector !== undefined || overlayOpen;
  // A sheet that no longer applies is closed, so growing the window never
  // leaves a scrim behind or brings the sheet back later.
  const navSheetOpen = navSheet && mode === "narrow" && !cover;
  const inspectorSheetOpen = (inspectorSheet || overlayOpen) && mode !== "wide";
  // The Inspector docks in wide, which ends its sheet for good: shrinking
  // again must not bring the modal back without a click.
  if (mode === "wide" && inspectorSheet) setInspectorSheet(false);
  const inspectorDocked = mode === "wide" && (inspectorOpen || overlayOpen) && hasInspector;
  // A drag shows its sidebar live and saves it once, on release.
  const [drag, setDrag] = useState<SidebarLayout>();
  // A narrow window takes the edge away mid-drag, with no release to end
  // it: the drag is dropped, so the saved layout shows again.
  if (mode === "narrow" && drag) setDrag(undefined);
  const shownLayout = drag ?? sidebarLayout;
  // An editor open in the tree keeps it docked over the rail form, so a
  // draft is never left with nowhere to show; the rail comes back when it closes.
  const navDocked = mode !== "narrow" && (shownLayout.form === "tree" || editing || treeHeld);
  const railDocked = !navDocked;
  // Each panel keeps its pixel width and the work area takes the rest. A
  // window too small for both narrows the tree first, then the Inspector,
  // each to its narrowest at most.
  const inspectorKept = clampInspector(
    inspectorWidth,
    width - MAIN_MIN - (navDocked ? MIN_WIDTH : RAIL_WIDTH),
  );
  // The widest tree: the window's room after the work area's minimum and the
  // Inspector, capped at the tree's own widest. The edge advertises, drags
  // and keys to this one value.
  const maxTree = clampWidth(MAX_WIDTH, width - MAIN_MIN - (inspectorDocked ? inspectorKept : 0));
  const treeWidth = clampWidth(shownLayout.width, maxTree);
  // The widest Inspector: the room the sidebar and the work area's minimum
  // leave, so its edge takes room from the work area only.
  const maxInspector = clampInspector(
    INSPECTOR_MAX,
    width - MAIN_MIN - (navDocked ? treeWidth : RAIL_WIDTH),
  );
  // A drag of the Inspector's edge shows live and saves once, on release; an
  // Inspector that stops docking drops it.
  const [inspectorDrag, setInspectorDrag] = useState<number | undefined>();
  if (!inspectorDocked && inspectorDrag !== undefined) setInspectorDrag(undefined);
  const inspectorPx = clampInspector(inspectorDrag ?? inspectorWidth, maxInspector);
  const dismiss = useCallback(() => {
    onNavSheetChange(false);
    onDismiss?.();
  }, [onDismiss, onNavSheetChange]);
  const closeInspectorSheet = useCallback(() => {
    setInspectorSheet(false);
    if (overlayOpen) onCloseInspectorOverlay?.();
  }, [overlayOpen, onCloseInspectorOverlay]);

  const navShown = mode === "narrow" ? navSheetOpen : navDocked;
  useLayoutEffect(
    () => onSidebarVisibilityChange?.(navShown && !cover),
    [navShown, cover, onSidebarVisibilityChange],
  );
  const toggleLabel =
    mode === "narrow"
      ? navSheetOpen
        ? "Hide hosts"
        : "Show hosts"
      : navDocked
        ? "Collapse sidebar"
        : "Expand sidebar";
  const inspectorShown = width > 0 && (inspectorDocked || inspectorSheetOpen) && hasInspector;

  useEffect(
    () => onInspectorVisibilityChange?.(inspectorShown && !cover),
    [inspectorShown, cover, onInspectorVisibilityChange],
  );

  const api = useMemo(
    () => ({ mode, dismiss, inspectorVisible: inspectorShown && !cover, hostMarksVisible: !cover }),
    [mode, dismiss, inspectorShown, cover],
  );

  return (
    <FrameContext value={api}>
      <div
        data-frame-mode={mode}
        className="flex h-dvh min-h-0 flex-col bg-background pt-[env(safe-area-inset-top)] text-foreground"
      >
        <header
          data-tauri-drag-region
          data-platform={platform}
          className={cx(
            "tm-desktop-titlebar relative isolate flex h-(--tm-caption-height) shrink-0 items-center gap-1 bg-surface-1 pr-1.5 [&>.tm-icon-btn[aria-pressed=false]]:text-faint [&>.tm-icon-btn[aria-pressed=true]:not(:hover)]:bg-transparent",
            mac ? "pl-3.5" : "pl-1.5",
          )}
        >
          {mac && windowControls}
          <IconButton
            // The sidebar toggle's glyph and the logo sit 14 px apart; with
            // the sidebar folded to the rail, the toggle centres over the
            // rail's icon column.
            className={cx("-mr-[3px]", !mac && railDocked && "ml-[9px]")}
            label={toggleLabel}
            icon={<PanelLeft />}
            // A narrow window's button opens and closes the hosts sheet: expanded, not pressed.
            {...(mode === "narrow" ? { "aria-expanded": navShown } : { pressed: navShown })}
            {...(shortcuts?.sidebar ? { kbd: shortcuts.sidebar } : {})}
            onClick={() =>
              mode === "narrow"
                ? onNavSheetChange(!navSheet)
                : onSidebarLayoutChange({
                    ...sidebarLayout,
                    form: navDocked ? "rail" : "tree",
                  })
            }
          />
          <AppMenu entries={menu} />
          <div data-tauri-drag-region className="min-w-0 flex-1 self-stretch" aria-hidden="true" />
          {mode === "narrow" ? (
            <IconButton
              label="Search commands"
              icon={<Search />}
              className={PALETTE_CENTRE}
              onClick={onSearch}
            />
          ) : (
            <Button
              size="sm"
              icon={<Search />}
              className={cx(
                PALETTE_CENTRE,
                "tm-palette-btn justify-start pointer-coarse:h-10 max-[1100px]:min-w-0",
              )}
              aria-label="Search commands"
              {...(shortcuts?.palette ? { kbd: shortcuts.palette } : {})}
              onClick={onSearch}
            >
              Search commands
            </Button>
          )}
          <IconButton
            label={inspectorShown ? "Hide Inspector" : "Show Inspector"}
            icon={<PanelRight />}
            pressed={inspectorShown}
            disabled={!hasInspector}
            {...(inspectorReason ? { reason: inspectorReason } : {})}
            onClick={() => {
              if (overlayOpen) onCloseInspectorOverlay?.();
              if (mode === "wide") setInspectorOpen(!inspectorShown);
              else setInspectorSheet(!inspectorShown);
            }}
          />
          {!mac && windowControls}
        </header>
        {banner}
        {cover}
        <div ref={body} className="flex min-h-0 flex-1" hidden={cover ? true : undefined}>
          {railDocked && (
            <div className="flex min-h-0 shrink-0" style={{ width: RAIL_WIDTH }}>
              {rail}
            </div>
          )}
          {navDocked && (
            <Mount host={navHost} className="flex min-h-0 shrink-0" style={{ width: treeWidth }} />
          )}
          {mode !== "narrow" && (
            <SidebarEdge
              layout={shownLayout}
              shown={navDocked ? treeWidth : RAIL_WIDTH}
              max={maxTree}
              body={body}
              onDrag={setDrag}
              onCommit={(next) => {
                setDrag(undefined);
                if (next.form !== sidebarLayout.form || next.width !== sidebarLayout.width) {
                  onSidebarLayoutChange(next);
                }
              }}
            />
          )}
          {/* Chrome is one surface: the work area around the pane cards takes the rail tone. */}
          <main className="min-w-0 flex-1 bg-surface-1">{children}</main>
          {inspectorDocked && (
            <InspectorEdge
              width={inspectorPx}
              max={maxInspector}
              body={body}
              onDrag={setInspectorDrag}
              onCommit={(next) => {
                setInspectorDrag(undefined);
                if (next !== inspectorWidth) onInspectorWidthChange?.(next);
              }}
            />
          )}
          {inspectorDocked && (
            <Mount
              host={inspectorHost}
              className="flex min-h-0 shrink-0 bg-surface-1"
              style={{ width: inspectorPx }}
            />
          )}
        </div>
        <footer
          aria-label="Status bar"
          className="flex h-6 shrink-0 items-center gap-3 bg-surface-1 px-3 text-[11px] text-muted"
        >
          <StatusLocation status={status} project={statusProject} branch={statusBranch} />
          {statusExtra ? (
            <div className="ml-auto flex shrink-0 items-center gap-2">{statusExtra}</div>
          ) : null}
        </footer>
        {navSheetOpen && (
          <Sheet label="Sidebar" onClose={dismiss}>
            {/* The sheet's Close button sits in the top corner; the content starts below it. */}
            <Mount host={navHost} className="flex h-full min-h-0 flex-col pt-10" />
          </Sheet>
        )}
        {inspectorSheetOpen && hasInspector && (
          <Sheet side="right" label="Inspector" onClose={closeInspectorSheet}>
            <Mount host={inspectorHost} className="flex h-full min-h-0 flex-col pt-10" />
          </Sheet>
        )}
        {createPortal(sidebar, navHost)}
        {hasInspector &&
          createPortal(
            <>
              <Activity mode={overlayOpen ? "hidden" : "visible"}>{inspector}</Activity>
              {inspectorOverlay}
            </>,
            inspectorHost,
          )}
      </div>
    </FrameContext>
  );
}

/**
 * The sidebar's right edge, a separator the user moves by pointer or by
 * key (spec 7.4-R5, 24-R1). A drag shows the result live through `onDrag`
 * and hands it to `onCommit` on release; Escape or a cancelled pointer
 * puts the sidebar back. Each move is O(1).
 */
function SidebarEdge({
  layout,
  shown,
  max,
  body,
  onDrag,
  onCommit,
}: {
  layout: SidebarLayout;
  /** The width the sidebar shows now: the docked tree's, or the rail's. */
  shown: number;
  max: number;
  body: React.RefObject<HTMLDivElement | null>;
  onDrag: (layout?: SidebarLayout) => void;
  onCommit: (layout: SidebarLayout) => void;
}) {
  const dragging = useRef<{ pointer: number; layout: SidebarLayout; keep: number } | undefined>(
    undefined,
  );
  /** Ends the drag; `pointer` limits it to the drag's own pointer. */
  const end = (el: HTMLElement, commit: boolean, pointer?: number) => {
    const was = dragging.current;
    if (!was || (pointer !== undefined && pointer !== was.pointer)) return;
    dragging.current = undefined;
    if (el.hasPointerCapture(was.pointer)) el.releasePointerCapture(was.pointer);
    if (commit) onCommit(was.layout);
    else onDrag(undefined);
  };
  return (
    // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- a focusable separator is the WAI-ARIA window splitter
    <hr
      aria-orientation="vertical"
      aria-label="Resize sidebar"
      aria-valuemin={RAIL_WIDTH}
      aria-valuemax={max}
      aria-valuenow={shown}
      aria-valuetext={layout.form === "rail" && shown === RAIL_WIDTH ? "Icon rail" : `${shown} px`}
      // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a window splitter takes focus
      tabIndex={0}
      data-form={layout.form}
      className="tm-sidebar-edge"
      onPointerDown={(e) => {
        // One pointer owns a drag; a second one pressed meanwhile is ignored.
        if (e.button !== 0 || dragging.current) return;
        e.preventDefault();
        try {
          e.currentTarget.setPointerCapture(e.pointerId);
        } catch {
          // A pointer the browser no longer tracks; the drag still follows its moves here.
        }
        dragging.current = { pointer: e.pointerId, layout, keep: layout.width };
        e.currentTarget.focus({ preventScroll: true });
      }}
      onPointerMove={(e) => {
        const was = dragging.current;
        if (!was || was.pointer !== e.pointerId) return;
        const left = body.current?.getBoundingClientRect().left ?? 0;
        const next = dragTo(was.layout, e.clientX - left, max, was.keep);
        if (next === was.layout) return;
        dragging.current = { ...was, layout: next };
        onDrag(next);
      }}
      onPointerUp={(e) => end(e.currentTarget, true, e.pointerId)}
      onPointerCancel={(e) => end(e.currentTarget, false, e.pointerId)}
      // Capture lost with no release, as when the window loses focus: the drag is dropped.
      onLostPointerCapture={(e) => end(e.currentTarget, false, e.pointerId)}
      onKeyDown={(e) => {
        if (dragging.current) {
          if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            end(e.currentTarget, false);
          }
          return;
        }
        // Keys move the edge from where it shows: a saved width wider than
        // the window allows shows clamped.
        const next = keyTo({ form: layout.form, width: clampWidth(layout.width, max) }, e.key, max);
        if (!next) return;
        e.preventDefault();
        onCommit(next);
      }}
    />
  );
}

/**
 * The Inspector's left edge, a separator the user moves by pointer or by key
 * (spec 7.5, 24-R1). A drag shows the width live through `onDrag` and hands
 * it to `onCommit` on release; Escape or a cancelled pointer puts the
 * Inspector back. Each move is O(1).
 */
function InspectorEdge({
  width,
  max,
  body,
  onDrag,
  onCommit,
}: {
  /** The width the Inspector shows now. */
  width: number;
  max: number;
  body: React.RefObject<HTMLDivElement | null>;
  onDrag: (width: number | undefined) => void;
  onCommit: (width: number) => void;
}) {
  const dragging = useRef<{ pointer: number; width: number } | undefined>(undefined);
  /** Ends the drag; `pointer` limits it to the drag's own pointer. */
  const end = (el: HTMLElement, commit: boolean, pointer?: number) => {
    const was = dragging.current;
    if (!was || (pointer !== undefined && pointer !== was.pointer)) return;
    dragging.current = undefined;
    if (el.hasPointerCapture(was.pointer)) el.releasePointerCapture(was.pointer);
    if (commit) onCommit(was.width);
    else onDrag(undefined);
  };
  return (
    // oxlint-disable-next-line jsx-a11y/no-noninteractive-element-interactions -- a focusable separator is the WAI-ARIA window splitter
    <hr
      aria-orientation="vertical"
      aria-label="Resize Inspector"
      aria-valuemin={INSPECTOR_MIN}
      aria-valuemax={max}
      aria-valuenow={width}
      aria-valuetext={`${width} px`}
      // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a window splitter takes focus
      tabIndex={0}
      className="tm-inspector-edge"
      onPointerDown={(e) => {
        // One pointer owns a drag; a second one pressed meanwhile is ignored.
        if (e.button !== 0 || dragging.current) return;
        e.preventDefault();
        try {
          e.currentTarget.setPointerCapture(e.pointerId);
        } catch {
          // A pointer the browser no longer tracks; the drag still follows its moves here.
        }
        dragging.current = { pointer: e.pointerId, width };
        e.currentTarget.focus({ preventScroll: true });
      }}
      onPointerMove={(e) => {
        const was = dragging.current;
        if (!was || was.pointer !== e.pointerId) return;
        const right = body.current?.getBoundingClientRect().right ?? 0;
        const next = clampInspector(right - e.clientX, max);
        if (next === was.width) return;
        dragging.current = { ...was, width: next };
        onDrag(next);
      }}
      onPointerUp={(e) => end(e.currentTarget, true, e.pointerId)}
      onPointerCancel={(e) => end(e.currentTarget, false, e.pointerId)}
      // Capture lost with no release, as when the window loses focus: the drag is dropped.
      onLostPointerCapture={(e) => end(e.currentTarget, false, e.pointerId)}
      onKeyDown={(e) => {
        if (dragging.current) {
          if (e.key === "Escape") {
            e.preventDefault();
            e.stopPropagation();
            end(e.currentTarget, false);
          }
          return;
        }
        const next = inspectorKeyTo(width, e.key, max);
        if (next === undefined) return;
        e.preventDefault();
        onCommit(next);
      }}
    />
  );
}

/** The app name with its menu: Open start screen, Settings, Quit. */
function AppMenu({ entries }: { entries: readonly MenuEntry[] }) {
  const menu = useMenu();
  return (
    <>
      <button
        type="button"
        {...menu.buttonProps}
        data-tip="App menu"
        className="tm-btn tm-btn-ghost tm-btn-sm h-[30px] gap-2 rounded-sm border-0 px-1.5 text-[13px] font-semibold tracking-[-0.2px] text-foreground"
      >
        <img
          src="/brand/tauminus-mark.svg"
          alt=""
          aria-hidden="true"
          draggable={false}
          className="size-4 shrink-0"
        />
        tauminus
      </button>
      {menu.at && (
        <Menu
          x={menu.at.x}
          y={menu.at.y}
          label="App menu"
          items={entries}
          onClose={menu.close}
          opener={menu.at.opener}
        />
      )}
    </>
  );
}

/** The element a slot's content renders into. It fills whatever container holds it. */
export function slotHost(): HTMLElement {
  const host = document.createElement("div");
  host.className = "flex min-h-0 w-full min-w-0 flex-1 flex-col";
  // Moving the host blurs what has focus, so the focused control and its
  // caret are kept to put back. Focus moving on to another control forgets them.
  const remember = (event: Event) => {
    const el = event.target;
    if (!(el instanceof HTMLElement)) return;
    const text = el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement ? el : null;
    focus.set(host, {
      el,
      start: text?.selectionStart ?? null,
      end: text?.selectionEnd ?? null,
      direction: text?.selectionDirection ?? null,
    });
  };
  for (const type of ["focusin", "input", "keyup", "mouseup", "select"]) {
    host.addEventListener(type, remember);
  }
  host.addEventListener("focusout", (event) => {
    // Removing a focused element fires focusout with nowhere for focus to go;
    // focus moving to another control is a choice, and ends the memory.
    if (event.relatedTarget !== null) focus.delete(host);
  });
  return host;
}

interface Focused {
  el: HTMLElement;
  start: number | null;
  end: number | null;
  direction: "forward" | "backward" | "none" | null;
}

/** The control that had focus in a slot host, and its selection, when the host was last used. */
const focus = new WeakMap<HTMLElement, Focused>();

/** Puts focus and the caret back on the control a move of `host` took them from. */
function restoreFocus(was: Focused | undefined): void {
  if (!was?.el.isConnected || document.activeElement === was.el) return;
  was.el.focus({ preventScroll: true });
  const el = was.el;
  if (
    was.start !== null &&
    was.end !== null &&
    (el instanceof HTMLInputElement || el instanceof HTMLTextAreaElement)
  ) {
    try {
      el.setSelectionRange(was.start, was.end, was.direction ?? "none");
    } catch {
      // An input type with no selection (number, email) keeps its caret at the end.
    }
  }
}

/**
 * A container that holds a slot's host. The host is moved here, not
 * recreated; a modal dialog inside it loses its modal state when the move
 * takes it out of the document, so it is made modal again.
 */
export function Mount({
  host,
  className,
  style,
}: {
  host: HTMLElement;
  className: string;
  style?: CSSProperties;
}) {
  const ref = useRef<HTMLDivElement>(null);
  useLayoutEffect(() => {
    // Taken first: the dialog focusing its first field below would overwrite it.
    const was = focus.get(host);
    ref.current?.appendChild(host);
    for (const dialog of host.querySelectorAll("dialog[open]")) {
      if (dialog instanceof HTMLDialogElement && !dialog.matches(":modal")) {
        dialog.removeAttribute("open");
        dialog.showModal();
      }
    }
    restoreFocus(was);
  }, [host]);
  return <div ref={ref} className={className} {...(style ? { style } : {})} />;
}
