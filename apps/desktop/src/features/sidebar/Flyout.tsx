// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type ReactNode,
  type RefObject,
  useEffect,
  useEffectEvent,
  useId,
  useLayoutEffect,
  useRef,
} from "react";
import { createPortal } from "react-dom";

import { IconButton } from "@/design/Button.tsx";
import { PanelLeft } from "@/design/icons.tsx";
import { composing, trapTab } from "@/design/focus.ts";
import { menuRestoredFocus } from "@/design/Menu.tsx";
import { EDGE, clampToWindow } from "@/design/position.ts";

/** The flyout's width and tallest height in CSS px. */
const FLYOUT_WIDTH = 280;
const FLYOUT_MAX_HEIGHT = 460;
/** Space between the rail button and the flyout. */
const GAP = 6;

const ROW = "[data-flyout-row]";

/**
 * The behaviour every rail flyout shares: it is placed beside its opener and
 * kept in the window as either resizes; focus starts on the first row;
 * Escape closes and gives the opener focus back; a press or focus outside
 * closes it; Tab stays inside; Up, Down, Home and End move through the rows.
 * Returns the id a row's portalled menu must carry so using it does not read
 * as a press outside. `HostFlyout` and `AgentsFlyout` both use this.
 */
export function useFlyout(
  ref: RefObject<HTMLDialogElement | null>,
  opener: HTMLElement,
  onClose: (refocus: boolean) => void,
  onFocusLost?: () => void,
  placement: "beside" | "above-end" = "beside",
): string {
  const menuId = useId();
  const close = useEffectEvent((refocus: boolean) => onClose(refocus));

  // Placed beside the opener, then kept in the window as the window or the
  // flyout's own size changes, such as a list that grows or an error that
  // wraps. O(1) per resize.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return undefined;
    const place = () => {
      const anchor = opener.getBoundingClientRect();
      const view = { w: window.innerWidth, h: window.innerHeight };
      const above = placement === "above-end";
      const height = above
        ? Math.min(420, anchor.top - GAP - EDGE)
        : Math.min(FLYOUT_MAX_HEIGHT, view.h - 2 * EDGE);
      el.style.maxHeight = `${Math.max(0, height)}px`;
      const used = getComputedStyle(el);
      const at = clampToWindow(
        above ? anchor.right - parseFloat(used.width) : anchor.right + GAP,
        above ? anchor.top - GAP - parseFloat(used.height) : anchor.top,
        { w: parseFloat(used.width), h: parseFloat(used.height) },
        view,
      );
      el.style.left = `${at.left}px`;
      el.style.top = `${at.top}px`;
      el.style.visibility = "visible";
    };
    const list = opener.closest(".tm-rail-hosts");
    const follow = () => {
      const bounds = list?.getBoundingClientRect();
      const button = opener.getBoundingClientRect();
      if (bounds && (button.bottom <= bounds.top || button.top >= bounds.bottom)) {
        close(false);
        return;
      }
      place();
    };
    list?.addEventListener("scroll", follow);
    place();
    window.addEventListener("resize", follow);
    // Moving the box leaves its size alone and the max height only changes
    // with the window, so the observer settles after one placement.
    const grown = new ResizeObserver(follow);
    if (list) grown.observe(list);
    grown.observe(el);
    grown.observe(opener);
    return () => {
      list?.removeEventListener("scroll", follow);
      window.removeEventListener("resize", follow);
      grown.disconnect();
    };
  }, [opener, placement, ref]);

  // Focus moves in once, to the row of what shows, else the first row.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const rows = el.querySelectorAll<HTMLElement>(ROW);
    const current = el.querySelector<HTMLElement>(`${ROW}[aria-current="true"]`);
    (current ?? rows[0] ?? el).focus();
    // Only on open: a list that changes later keeps the focus where the user put it.
  }, [ref]);

  const lost = useEffectEvent(() => onFocusLost?.());

  // The flyout is non-modal and adds no layer, so app shortcuts still run
  // while it shows. It closes once a press or the keyboard goes elsewhere,
  // such as into a palette a shortcut opened.
  useEffect(() => {
    const root = ref.current;
    const outside = (t: EventTarget | null) =>
      t instanceof Node &&
      !root?.contains(t) &&
      !opener.contains(t) &&
      !(t instanceof Element && t.closest('[role="menu"]')?.id === menuId);
    const away = (e: PointerEvent) => {
      if (!menuRestoredFocus(e) && outside(e.target)) close(false);
    };
    const left = (e: FocusEvent) => {
      if (outside(e.relatedTarget)) close(false);
    };
    window.addEventListener("pointerdown", away);
    root?.addEventListener("focusout", left);
    return () => {
      window.removeEventListener("pointerdown", away);
      root?.removeEventListener("focusout", left);
    };
  }, [menuId, opener, ref]);

  // Keys go to the dialog's own listener: Escape, Tab kept inside, and
  // Up, Down, Home and End through the rows.
  useEffect(() => {
    const root = ref.current;
    if (!root) return undefined;
    const onKey = (e: KeyboardEvent) => flyoutKey(e, root, close);
    root.addEventListener("keydown", onKey);
    return () => root.removeEventListener("keydown", onKey);
  }, [ref]);

  // Focus inside a flyout that goes away, with nothing taking it, would
  // fall to the page; the owner gets to place it. A layout cleanup runs
  // before React removes the dialog, so focus is still where the user left it.
  useLayoutEffect(() => {
    const root = ref.current;
    return () => {
      if (!root?.contains(document.activeElement)) return;
      queueMicrotask(() => {
        const now = document.activeElement;
        if (!now || now === document.body || !now.isConnected) lost();
      });
    };
  }, [ref]);

  return menuId;
}

export function Flyout({
  label,
  opener,
  onClose,
  onFocusLost,
  onPin,
  heading,
  children,
}: {
  label: string;
  opener: HTMLElement;
  onClose: (refocus: boolean) => void;
  onFocusLost?: (() => void) | undefined;
  onPin?: (() => void) | undefined;
  heading: ReactNode;
  children: (menuId: string) => ReactNode;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  const menuId = useFlyout(ref, opener, onClose, onFocusLost);

  return createPortal(
    // Shown without a backdrop: the rail and the work area stay usable.
    <dialog
      ref={ref}
      open
      aria-label={label}
      className="tm-flyout"
      tabIndex={-1}
      style={{ left: 0, top: 0, width: FLYOUT_WIDTH, visibility: "hidden" }}
    >
      <div className="tm-flyout-head">
        {heading}
        {onPin && (
          <IconButton size="sm" label="Pin sidebar open" icon={<PanelLeft />} onClick={onPin} />
        )}
      </div>
      <div className="tm-flyout-body">{children(menuId)}</div>
    </dialog>,
    document.body,
  );
}

/**
 * A key in the flyout: Escape closes it, Tab stays inside, and Up, Down,
 * Home and End move through the rows. O(R) for R rows.
 */
function flyoutKey(e: KeyboardEvent, root: HTMLElement, close: (refocus: boolean) => void): void {
  if (composing(e) || (e.target instanceof HTMLInputElement && e.key !== "Tab")) return;
  if (e.key === "Escape") {
    e.preventDefault();
    e.stopPropagation();
    close(true);
    return;
  }
  if (e.key === "Tab") {
    trapTab(e, root);
    return;
  }
  const rows = Array.from(root.querySelectorAll<HTMLElement>(ROW));
  if (rows.length === 0) return;
  const i = rows.findIndex((row) => row === document.activeElement);
  const to =
    e.key === "ArrowDown"
      ? i + 1
      : e.key === "ArrowUp"
        ? i < 0
          ? rows.length - 1
          : i - 1
        : e.key === "Home"
          ? 0
          : e.key === "End"
            ? rows.length - 1
            : undefined;
  if (to === undefined) return;
  e.preventDefault();
  rows[((to % rows.length) + rows.length) % rows.length]?.focus();
}
