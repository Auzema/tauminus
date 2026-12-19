// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type KeyboardEvent,
  type MouseEvent,
  type ReactNode,
  useEffect,
  useId,
  useLayoutEffect,
  useRef,
  useState,
} from "react";
import { createPortal } from "react-dom";

import { cx, uniqueKeys } from "./cx.ts";
import { ArrowLeft, Check, ChevronRight } from "./icons.tsx";
import { composing, FOCUSABLE, LAYER_ATTR, PRESS_FOCUS_ATTR } from "./focus.ts";
import { clampToWindow, EDGE } from "./position.ts";
import { describedBy } from "./reason.tsx";

export interface MenuItem {
  label: string;
  icon?: ReactNode;
  /** Drill into another level of this menu, without moving its anchor. */
  submenu?: readonly MenuEntry[];
  /** Absent on unavailable items and submenu triggers. */
  run?: () => void;
  /** Disclosure items change the menu in place. */
  expanded?: boolean;
  /** An independent checkbox that stays open while the user picks a command. */
  toggled?: boolean;
  /** Why the item is unavailable. Announced separately from the label and shortcut. */
  reason?: string;
  danger?: boolean;
  /** Text at the right edge. */
  hint?: string;
  /** A formatted keyboard shortcut. Other details stay in hint. */
  kbd?: string;
  /** An additional description already rendered by the menu's caller. */
  descriptionId?: string;
  /**
   * One choice of a set, such as a layout: a radio item, checked when it is
   * the current one, with a check mark at the right edge.
   */
  checked?: boolean;
}
/** A group's title. The items after it, up to the next title or separator, are the group. */
interface MenuHeading {
  heading: string;
}
export type MenuEntry = MenuItem | MenuHeading | "sep";

export interface MenuProps {
  id?: string;
  focusDisabled?: boolean;
  /** Tooltip reasons require keyboard stops. Touch devices always show the reason inline. */
  disabledReason?: "inline" | "tooltip";
  compact?: boolean;
  x: number;
  y: number;
  label: string;
  items: readonly MenuEntry[];
  /** `refocus` is true when focus should go back to the element that opened it. */
  onClose: (refocus: boolean) => void;
  /** The element that opened the menu. A press on it is not "outside": the opener toggles the menu. */
  opener?: HTMLElement;
  /** Return to the opener for outside presses that cannot take focus. */
  refocusOnOutside?: boolean;
  /** Shown above the items, such as where a launcher opens; it describes the menu. */
  head?: ReactNode;
  /** Target context that should be announced without a visible heading. */
  description?: ReactNode;
  /** `end`: `x` is the menu's right edge, for a button at the right of a bar. */
  align?: "start" | "end";
}

const ITEM = '[role^="menuitem"]';
const PRESS_FOCUSABLE = `:is(${FOCUSABLE},[tabindex],[contenteditable]:not([contenteditable="false"]),summary,[${PRESS_FOCUS_ATTR}]):not(:disabled)`;
const pressesRestoringFocus = new WeakSet<PointerEvent>();

/** A parent flyout should stay open when its menu returns focus to an opener inside it. */
export function menuRestoredFocus(event: PointerEvent): boolean {
  return pressesRestoringFocus.has(event);
}

const entryKey = (it: MenuEntry): string =>
  it === "sep" ? "\u0000sep" : "heading" in it ? `\u0000${it.heading}` : it.label;

/**
 * A menu at a point. Up and Down move and wrap, Home and End jump, Escape
 * closes and returns focus to the opener. An unavailable item stays in the
 * list and shows its reason; a menu with no available item takes focus
 * itself, so Escape still closes it. A heading starts a group of items. The
 * box is clamped 8 px inside the window.
 */
export function Menu({
  id,
  x,
  y,
  label: rootLabel,
  items: rootItems,
  compact,
  onClose,
  opener,
  refocusOnOutside = false,
  focusDisabled = false,
  disabledReason = "inline",
  head,
  description,
  align = "start",
}: MenuProps) {
  const ref = useRef<HTMLDivElement>(null);
  const lastAnchor = useRef<{ x: number; y: number }>(undefined);
  const baseId = useId();
  const explainOnFocus =
    disabledReason === "tooltip" &&
    window.matchMedia("(hover: hover) and (pointer: fine)").matches &&
    !window.matchMedia("(any-pointer: coarse)").matches;
  const focusable = focusDisabled ? ITEM : `${ITEM}:not([aria-disabled="true"])`;
  // Resolve each level against fresh props so agent activity, availability
  // and callbacks remain live while a submenu is open.
  const [trail, setTrail] = useState<string[]>([]);
  const previousTrail = useRef(trail);
  let label = rootLabel;
  let items = rootItems;
  for (const [depth, name] of trail.entries()) {
    const parent = items.find(
      (it): it is MenuItem => it !== "sep" && "label" in it && it.label === name && !!it.submenu,
    );
    if (!parent?.submenu) {
      setTrail(trail.slice(0, depth));
      break;
    }
    label = parent.label.replace(/\u2026$/u, "");
    items = parent.submenu;
  }
  const back = () => {
    setTrail(trail.slice(0, -1));
  };
  if (trail.length) {
    items = [{ label: "Back", icon: <ArrowLeft />, expanded: true, run: back }, "sep", ...items];
  }
  const keys = uniqueKeys(items.map(entryKey));

  // The rendered contents can resize the menu even when its anchor stays put.
  useLayoutEffect(() => {
    const el = ref.current;
    if (!el) return;
    const moved = lastAnchor.current?.x !== x || lastAnchor.current.y !== y;
    lastAnchor.current = { x, y };
    // Keep a top-half trigger reachable as asynchronous items and reasons arrive.
    // Pointer menus and triggers with more room above still clamp to the window.
    const below =
      opener && y <= window.innerHeight / 2 && y >= opener.getBoundingClientRect().bottom;
    const start = below ? Math.max(EDGE, y) : EDGE;
    el.style.maxHeight = `${window.innerHeight - start - EDGE}px`;
    // Measure away from the right edge, where an auto width could shrink.
    el.style.left = "0px";
    el.style.top = "0px";
    // The used size keeps its fraction of a pixel, which offsetWidth rounds away
    // (text is fractionally wide on some platforms), and ignores the pop-in
    // transform, which getBoundingClientRect would include.
    const used = getComputedStyle(el);
    const at = clampToWindow(
      align === "end" ? x - parseFloat(used.width) : x,
      y,
      { w: parseFloat(used.width), h: parseFloat(used.height) },
      { w: window.innerWidth, h: window.innerHeight },
    );
    el.style.left = `${at.left}px`;
    el.style.top = `${at.top}px`;
    el.style.visibility = "visible";
    const old = previousTrail.current;
    previousTrail.current = trail;
    if (old !== trail || moved || document.activeElement === document.body) {
      const triggers = el.querySelectorAll<HTMLElement>('[aria-haspopup="menu"]');
      const previous =
        old.length > trail.length &&
        Array.from(triggers).find((item) => item.dataset["submenu"] === old[trail.length]);
      const first = el.querySelectorAll<HTMLElement>(focusable);
      (previous || (trail.length ? first[1] : undefined) || first[0] || el).focus();
    }
  });

  useEffect(() => {
    const away = (e: PointerEvent) => {
      const t = e.target;
      if (t instanceof Node && (ref.current?.contains(t) || opener?.contains(t))) return;
      const takesFocus = t instanceof Element && t.closest(PRESS_FOCUSABLE);
      const control = t instanceof Element ? t.closest("label")?.control : null;
      const refocus = refocusOnOutside && !takesFocus && !control?.matches(PRESS_FOCUSABLE);
      if (refocus) {
        pressesRestoringFocus.add(e);
        e.preventDefault();
      }
      onClose(refocus);
    };
    const blur = () => onClose(false);
    document.addEventListener("pointerdown", away);
    window.addEventListener("resize", blur);
    window.addEventListener("blur", blur);
    return () => {
      document.removeEventListener("pointerdown", away);
      window.removeEventListener("resize", blur);
      window.removeEventListener("blur", blur);
    };
  }, [onClose, opener, refocusOnOutside]);

  const onKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if (composing(e.nativeEvent)) return;
    // Arrows reach explanations. Home and End keep their existing command targets.
    const arrows = e.key === "ArrowDown" || e.key === "ArrowUp";
    const selector = explainOnFocus && arrows ? ITEM : focusable;
    const els = Array.from(ref.current?.querySelectorAll<HTMLElement>(selector) ?? []);
    const i = els.findIndex((el) => el === document.activeElement);
    const move = (to: number) => {
      e.preventDefault();
      if (els.length > 0) els[((to % els.length) + els.length) % els.length]?.focus();
    };
    if (e.key === "ArrowRight" && els[i]?.hasAttribute("data-submenu")) {
      e.preventDefault();
      e.stopPropagation();
      els[i]?.click();
    } else if (trail.length && (e.key === "Escape" || e.key === "ArrowLeft")) {
      e.preventDefault();
      e.stopPropagation();
      back();
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      onClose(true);
    } else if (e.key === "ArrowDown") move(i + 1);
    else if (e.key === "ArrowUp") move(i < 0 ? -1 : i - 1);
    else if (e.key === "Home") move(0);
    else if (e.key === "End") move(-1);
    else if (e.key === "Tab") onClose(true);
  };

  const renderItem = (it: MenuItem, i: number) => {
    const off = !it.run && !it.submenu;
    const reason = off ? it.reason : undefined;
    return (
      <button
        key={keys[i]}
        type="button"
        role={
          it.toggled !== undefined
            ? "menuitemcheckbox"
            : it.checked !== undefined
              ? "menuitemradio"
              : "menuitem"
        }
        aria-checked={it.toggled ?? it.checked}
        className={cx("tm-menu-item", it.danger && "tm-menu-danger")}
        aria-expanded={it.submenu ? false : it.expanded}
        aria-haspopup={it.submenu ? "menu" : undefined}
        data-submenu={it.submenu ? it.label : undefined}
        aria-disabled={off || undefined}
        aria-labelledby={`${baseId}-l${i}`}
        aria-describedby={describedBy(
          reason ? `${baseId}-${i}` : undefined,
          it.hint ? `${baseId}-h${i}` : undefined,
          it.kbd ? `${baseId}-k${i}` : undefined,
          it.descriptionId,
        )}
        tabIndex={-1}
        data-reason={it.reason}
        data-reason-tip={explainOnFocus ? "" : undefined}
        onClick={() => {
          if (off) return;
          if (it.submenu) {
            setTrail([...trail, it.label]);
            return;
          }
          if (it.expanded === undefined && it.toggled === undefined) onClose(true);
          it.run?.();
        }}
      >
        {it.icon}
        <span id={`${baseId}-l${i}`} className="shrink-0 whitespace-nowrap">
          {it.label}
        </span>
        {reason && explainOnFocus ? (
          <span hidden id={`${baseId}-${i}`}>
            {reason}
          </span>
        ) : null}
        {(reason && !explainOnFocus) || it.hint || it.kbd ? (
          <span className="tm-menu-note">
            {reason && !explainOnFocus ? (
              <small id={`${baseId}-${i}`} data-tip={reason}>
                {reason}
              </small>
            ) : null}
            {it.kbd ? <kbd id={`${baseId}-k${i}`}>{it.kbd}</kbd> : null}
            {it.hint ? <small id={`${baseId}-h${i}`}>{it.hint}</small> : null}
          </span>
        ) : null}
        {it.submenu ? <ChevronRight className="ml-auto size-3.5 shrink-0 text-muted" /> : null}
        {it.checked ? (
          <Check aria-hidden className="ml-auto size-3.5 shrink-0 text-foreground" />
        ) : null}
      </button>
    );
  };

  // Items after a heading go in a group named by it, up to the next heading
  // or separator. O(n) for n entries.
  const body: ReactNode[] = [];
  let group: { at: number; heading: string; items: ReactNode[] } | undefined;
  const endGroup = () => {
    if (!group) return;
    const headingId = `${baseId}-g${group.at}`;
    body.push(
      <div key={keys[group.at]} role="group" aria-labelledby={headingId}>
        <div id={headingId} role="presentation" className="tm-menu-heading">
          {group.heading}
        </div>
        {group.items}
      </div>,
    );
    group = undefined;
  };
  items.forEach((it, i) => {
    if (it === "sep") {
      endGroup();
      // oxlint-disable-next-line jsx-a11y/control-has-associated-label -- a separator has no label
      body.push(<div key={keys[i]} className="tm-menu-sep" role="separator" />);
    } else if ("heading" in it) {
      endGroup();
      group = { at: i, heading: it.heading, items: [] };
    } else {
      (group ? group.items : body).push(renderItem(it, i));
    }
  });
  endGroup();

  return createPortal(
    <div
      ref={ref}
      id={id}
      className={cx("tm-menu", compact && "tm-menu-compact")}
      role="menu"
      aria-label={label}
      aria-describedby={describedBy(
        description ? `${baseId}-description` : undefined,
        head ? `${baseId}-head` : undefined,
      )}
      tabIndex={-1}
      // Measured at 0,0 first: a box placed at a far x would shrink to its
      // minimum width and be clamped using that width.
      style={{ left: 0, top: 0, visibility: "hidden" }}
      {...{ [LAYER_ATTR]: "" }}
      onKeyDown={onKeyDown}
    >
      {description ? (
        <div id={`${baseId}-description`} className="tm-sr">
          {description}
        </div>
      ) : null}
      {head ? (
        <div id={`${baseId}-head`} role="presentation" className="tm-menu-head">
          {head}
        </div>
      ) : null}
      {body}
    </div>,
    document.body,
  );
}

export interface MenuAnchor {
  x: number;
  y: number;
  opener: HTMLElement;
}

/**
 * State and handlers for an element that has a menu. Right-click opens at the
 * pointer; Shift+F10, the Menu key and a button open under the element, and the
 * same button closes it again. Spread `triggerProps` on the row, call
 * `openAt(button)` from a button and pass `at.opener` to `<Menu opener>`.
 * Spread `triggerProps` on a row (right-click, Shift+F10, the Menu key,
 * aria-haspopup="menu") and `buttonProps` on a button (aria-haspopup,
 * aria-expanded and the click that opens and closes the menu).
 */
export function useMenu() {
  const [at, setAt] = useState<MenuAnchor | null>(null);
  const openAt = (el: HTMLElement, x?: number, y?: number) => {
    if (at?.opener === el && x === undefined) {
      setAt(null);
      return;
    }
    const r = el.getBoundingClientRect();
    setAt({ x: x ?? r.left + 16, y: y ?? r.bottom + 2, opener: el });
  };
  const triggerProps = {
    /** For a row: announces a menu behind it. A row gets no aria-expanded, which would mean tree expansion; a button uses `buttonProps`. */
    "aria-haspopup": "menu" as const,
    onContextMenu: (e: MouseEvent<HTMLElement>) => {
      e.preventDefault();
      e.stopPropagation();
      openAt(e.currentTarget, e.clientX, e.clientY);
    },
    onKeyDown: (e: KeyboardEvent<HTMLElement>) => {
      if (e.key === "ContextMenu" || (e.key === "F10" && e.shiftKey)) {
        e.preventDefault();
        e.stopPropagation();
        openAt(e.currentTarget);
      }
    },
  };
  /** For a button that opens the menu: announces the menu, its open state, and opens or closes it. */
  const buttonProps = {
    "aria-haspopup": "menu" as const,
    "aria-expanded": at !== null,
    onClick: (e: MouseEvent<HTMLElement>) => openAt(e.currentTarget),
  };
  const close = (refocus: boolean) => {
    const opener = at?.opener;
    setAt(null);
    if (refocus) opener?.focus();
  };
  return { at, openAt, triggerProps, buttonProps, close };
}
