// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { createPortal } from "react-dom";
import {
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
import { type MenuEntry, Menu, useMenu } from "@/design/Menu.tsx";
import { PanelLeft, PanelRight, Search, TerminalMark } from "@/design/icons.tsx";
import { Sheet } from "@/design/Sheet.tsx";

import {
  type FrameMode,
  INSPECTOR_WIDTH,
  SIDEBAR_WIDTH,
  type StatusHost,
  frameMode,
  statusText,
} from "./frame.ts";

/** What the frame tells what sits in its sidebar slot. */
export interface FrameApi {
  mode: FrameMode;
  /** Closes the sidebar sheet of a narrow window, so the work area shows. A no-op when docked. */
  dismiss: () => void;
}

const FrameContext = createContext<FrameApi>({ mode: "wide", dismiss: () => {} });

/** The frame around the caller: its layout mode, and a way to put its sheet away. */
export function useFrame(): FrameApi {
  return use(FrameContext);
}

export interface FrameProps {
  /** The sidebar's content. It reads `useFrame()` to put a narrow window's sheet away. */
  sidebar: ReactNode;
  /** The Inspector's content. Absent until the Inspector exists; its toggle then says why it is off. */
  inspector?: ReactNode;
  inspectorReason?: string;
  /** The work area. */
  children: ReactNode;
  /** Shown between the header and the body, such as the update banner. */
  banner?: ReactNode;
  status: StatusHost;
  /** Whether the user wants the sidebar docked. A narrow window shows a sheet instead and leaves this alone. */
  sidebarOpen: boolean;
  onSidebarOpenChange: (open: boolean) => void;
  /** The app menu's entries. An entry with no `run` is unavailable and shows its reason. */
  menu: readonly MenuEntry[];
  onSearch: () => void;
  /** A sheet went away: hand the keyboard back to the work area. */
  onDismiss?: () => void;
  /** Whether the narrow window's sidebar sheet is open. Held by the caller so a command can open it. */
  navSheet: boolean;
  onNavSheetChange: (open: boolean) => void;
  /** The layout mode, each time it changes. */
  onModeChange?: (mode: FrameMode) => void;
  shortcuts?: { sidebar?: string; palette?: string };
}

/**
 * The window: a header, a body with a sidebar, the work area and an
 * Inspector, and a status bar. The body's own width decides the mode (see
 * `frameMode`): what does not fit beside the work area becomes a sheet over
 * it. The OS draws the window controls. O(1) per render.
 */
export function Frame({
  sidebar,
  inspector,
  inspectorReason,
  children,
  banner,
  status,
  sidebarOpen,
  onSidebarOpenChange,
  menu,
  onSearch,
  onDismiss,
  navSheet,
  onNavSheetChange,
  onModeChange,
  shortcuts,
}: FrameProps) {
  const body = useRef<HTMLDivElement>(null);
  const [width, setWidth] = useState(1280);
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
  // A sheet that no longer applies is closed, so growing the window never
  // leaves a scrim behind or brings the sheet back later.
  const navSheetOpen = navSheet && mode === "narrow";
  const inspectorSheetOpen = inspectorSheet && mode !== "wide";
  // The Inspector docks in wide, which ends its sheet for good: shrinking
  // again must not bring the modal back without a click.
  if (mode === "wide" && inspectorSheet) setInspectorSheet(false);
  // An editor open in the sidebar keeps the dock up even when the user hid it,
  // so a draft is never left with nowhere to show; the dock goes when it closes.
  const navDocked = mode !== "narrow" && (sidebarOpen || editing);
  const inspectorDocked = mode === "wide" && inspectorOpen && inspector !== undefined;
  const dismiss = useCallback(() => {
    onNavSheetChange(false);
    onDismiss?.();
  }, [onDismiss, onNavSheetChange]);
  const closeInspectorSheet = useCallback(() => {
    setInspectorSheet(false);
    onDismiss?.();
  }, [onDismiss]);

  const navShown = mode === "narrow" ? navSheetOpen : navDocked;
  const inspectorShown =
    inspector !== undefined && (mode === "wide" ? inspectorOpen : inspectorSheetOpen);

  const api = useMemo(() => ({ mode, dismiss }), [mode, dismiss]);

  return (
    <FrameContext value={api}>
      <div
        data-frame-mode={mode}
        className="flex h-dvh min-h-0 flex-col bg-background pt-[env(safe-area-inset-top)] text-foreground"
      >
        <header className="flex h-10 shrink-0 items-center gap-1 border-b border-line bg-background px-1.5">
          <IconButton
            label={navShown ? "Hide sidebar" : "Show sidebar"}
            icon={<PanelLeft />}
            pressed={navShown}
            {...(shortcuts?.sidebar ? { kbd: shortcuts.sidebar } : {})}
            onClick={() =>
              mode === "narrow" ? onNavSheetChange(!navSheet) : onSidebarOpenChange(!sidebarOpen)
            }
          />
          <AppMenu entries={menu} />
          <div className="min-w-0 flex-1" aria-hidden="true" />
          {mode === "narrow" ? (
            <IconButton label="Search commands" icon={<Search />} onClick={onSearch} />
          ) : (
            <Button
              size="sm"
              icon={<Search />}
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
            disabled={inspector === undefined}
            {...(inspectorReason ? { reason: inspectorReason } : {})}
            onClick={() =>
              mode === "wide"
                ? setInspectorOpen(!inspectorOpen)
                : setInspectorSheet(!inspectorSheet)
            }
          />
        </header>
        {banner}
        <div ref={body} className="flex min-h-0 flex-1">
          {navDocked && (
            <Mount
              host={navHost}
              className="flex min-h-0 shrink-0"
              style={{ width: SIDEBAR_WIDTH }}
            />
          )}
          <main className="min-w-0 flex-1 bg-terminal">{children}</main>
          {inspectorDocked && (
            <Mount
              host={inspectorHost}
              className="flex min-h-0 shrink-0 border-l border-line"
              style={{ width: INSPECTOR_WIDTH }}
            />
          )}
        </div>
        <footer
          aria-label="Status bar"
          className="flex h-6 shrink-0 items-center gap-3 border-t border-line bg-background px-3 text-[12px] text-muted"
        >
          <span className="truncate">{statusText(status)}</span>
        </footer>
        {navSheetOpen && (
          <Sheet label="Sidebar" onClose={dismiss}>
            {/* The sheet's Close button sits in the top corner; the content starts below it. */}
            <Mount host={navHost} className="flex h-full min-h-0 flex-col pt-10" />
          </Sheet>
        )}
        {inspectorSheetOpen && inspector !== undefined && (
          <Sheet side="right" label="Inspector" onClose={closeInspectorSheet}>
            <Mount host={inspectorHost} className="flex h-full min-h-0 flex-col pt-10" />
          </Sheet>
        )}
        {createPortal(sidebar, navHost)}
        {inspector !== undefined && createPortal(inspector, inspectorHost)}
      </div>
    </FrameContext>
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
        className="tm-btn tm-btn-ghost tm-btn-sm gap-1.5 font-semibold"
      >
        <TerminalMark />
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
function slotHost(): HTMLElement {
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
function Mount({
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
