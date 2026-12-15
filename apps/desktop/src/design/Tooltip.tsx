// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { createPortal } from "react-dom";

import { composing } from "./focus.ts";
import { clampAxis } from "./position.ts";

/** Delay before a tooltip shows on pointer hover. Keyboard focus shows it at once. */
export const TOOLTIP_DELAY_MS = 350;

/** Grace period for the pointer to travel from the control onto the tooltip (WCAG 1.4.13, hoverable). */
export const TOOLTIP_LEAVE_MS = 150;

interface Tip {
  text: string;
  kbd: string | undefined;
  preferAbove: boolean;
  /** The anchor's box, read when the tooltip was scheduled. */
  left: number;
  right: number;
  top: number;
  bottom: number;
}

function unavailable(el: HTMLElement): boolean {
  return el.hasAttribute("disabled") || el.getAttribute("aria-disabled") === "true";
}

/** The control's name: aria-label, else the text of its aria-labelledby, else its visible text. */
function nameOf(el: HTMLElement): string {
  const label = el.getAttribute("aria-label");
  if (label) return label;
  const by = el.getAttribute("aria-labelledby");
  if (by) {
    const text = by
      .split(/\s+/u)
      .map((id) => document.getElementById(id)?.textContent?.trim() ?? "")
      .join(" ")
      .trim();
    if (text) return text;
  }
  return (el.querySelector(".tm-btn-text") ?? el).textContent?.trim() ?? "";
}

/**
 * What a tooltip says for an element: the data-tip text, else the aria-label
 * of a button with no visible text, else the name of an unavailable control
 * that has a data-reason (its label, labelledby text or visible text). An
 * unavailable control appends its data-reason. Returns null for an element
 * that gets no tooltip.
 */
export function tooltipText(el: HTMLElement): string | null {
  const reason = unavailable(el) ? el.dataset["reason"] : undefined;
  const own = el.dataset["tip"] ?? el.getAttribute("aria-label") ?? (reason ? nameOf(el) : "");
  if (!own) return null;
  return reason ? `${own}. ${reason}` : own;
}

function target(node: EventTarget | null): HTMLElement | null {
  if (!(node instanceof Element)) return null;
  // Hovering a choice's label text counts as hovering its control.
  const el =
    node.closest<HTMLElement>("[data-tip], button[aria-label], [data-reason]") ??
    node.closest("label")?.querySelector<HTMLElement>("[data-reason]") ??
    null;
  if (!el) return null;
  // Menus and listboxes print a reason beside the item; no second copy. A
  // menu's note is one line, so it shows the whole reason it may cut short.
  if (el.closest('[role="menu"],[role="listbox"]') && !el.matches(".tm-menu-note > [data-tip]"))
    return null;
  if (el.dataset["tip"]) return el;
  // A control with visible text names itself; it gets a tooltip only for its reason.
  const text = (el.querySelector(".tm-btn-text") ?? el).textContent?.trim() ?? "";
  if (text !== "" && !(unavailable(el) && el.dataset["reason"])) return null;
  return el;
}

/**
 * One tooltip for the whole document, driven by attributes: `data-tip`,
 * `data-reason` and `data-kbd`, or the aria-label of an icon button. Mount it
 * once near the root. The tooltip never takes focus; it stays while the
 * pointer is on it and Escape dismisses it.
 */
export function TooltipLayer() {
  const [tip, setTip] = useState<Tip | null>(null);
  const box = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let leave: ReturnType<typeof setTimeout> | undefined;
    // True from the moment a tooltip is scheduled until it is gone; the
    // document-wide listeners do nothing otherwise.
    let armed = false;
    // True while a tooltip is on screen: Escape then belongs to the tooltip.
    let visible = false;
    // Only explicit help buttons keep their explanation open after activation.
    let pinned: HTMLElement | null = null;
    let focusedHelp: { anchor: HTMLElement; update: () => void } | undefined;
    let changes: MutationObserver | undefined;
    const hide = () => {
      if (!armed) return;
      changes?.disconnect();
      focusedHelp = undefined;
      pinned = null;
      armed = false;
      visible = false;
      clearTimeout(timer);
      clearTimeout(leave);
      setTip(null);
    };
    const show = (el: HTMLElement, delay: number) => {
      clearTimeout(timer);
      clearTimeout(leave);
      armed = true;
      const update = () => {
        const text = tooltipText(el);
        if (text === null) {
          hide();
          return;
        }
        // A stacked group can keep the tooltip clear of all its buttons.
        const r = (el.closest("[data-tip-bounds]") ?? el).getBoundingClientRect();
        visible = true;
        setTip({
          text,
          kbd: el.dataset["kbd"],
          preferAbove: el.dataset["tipSide"] === "top",
          left: r.left,
          right: r.right,
          top: r.top,
          bottom: r.bottom,
        });
      };
      const open = () => {
        changes?.disconnect();
        focusedHelp = undefined;
        if (!el.isConnected) {
          hide();
          return;
        }
        update();
        if (!el.hasAttribute("data-tip-toggle")) return;
        if (el.matches(":focus-visible")) focusedHelp = { anchor: el, update };
        changes = new MutationObserver((records) => {
          if (!el.isConnected || !el.dataset["tip"]) hide();
          else if (records.some((record) => record.type === "attributes")) update();
        });
        changes.observe(el, { attributes: true, attributeFilter: ["data-tip"] });
        // A refresh may replace the trigger or its container. Observe direct
        // children only, so output in an unrelated terminal is ignored.
        for (let parent = el.parentElement; parent; parent = parent.parentElement) {
          changes.observe(parent, { childList: true });
        }
      };
      if (delay === 0) open();
      else timer = setTimeout(open, delay);
    };
    const over = (e: PointerEvent) => {
      // Scrolling can retarget a stationary pointer. A pointermove below
      // lets real movement take over from keyboard focus.
      if (focusedHelp || pinned || e.pointerType === "touch") return;
      if (e.target instanceof Element && e.target.closest(".tm-tooltip")) {
        clearTimeout(leave);
        return;
      }
      const el = target(e.target);
      if (el) show(el, TOOLTIP_DELAY_MS);
      else if (armed) {
        clearTimeout(timer);
        clearTimeout(leave);
        leave = setTimeout(hide, TOOLTIP_LEAVE_MS);
      }
    };
    const move = (e: PointerEvent) => {
      if (!focusedHelp || pinned || e.pointerType === "touch" || !(e.target instanceof Node))
        return;
      if (focusedHelp.anchor.contains(e.target) || box.current?.contains(e.target)) return;
      focusedHelp = undefined;
      over(e);
    };
    const focus = (e: FocusEvent) => {
      const el = target(e.target);
      if (el && e.target instanceof Element && e.target.matches(":focus-visible")) show(el, 0);
      else hide();
    };
    const press = (e: PointerEvent) => {
      if (!pinned || !(e.target instanceof Node && pinned.contains(e.target))) hide();
    };
    const activate = (e: MouseEvent) => {
      const button =
        e.target instanceof Element &&
        e.target.closest<HTMLButtonElement>("button[data-tip-toggle]");
      if (!button) return;
      if (pinned === button) hide();
      else {
        pinned = button;
        show(button, 0);
      }
    };
    // On the window in the capture phase, ahead of an enclosing dialog's
    // listener: the first Escape dismisses the tooltip and goes no further.
    const key = (e: KeyboardEvent) => {
      // A composing Escape belongs to the input method and reaches the field untouched.
      if (e.key !== "Escape" || !visible || composing(e)) return;
      e.preventDefault();
      e.stopPropagation();
      hide();
    };
    document.addEventListener("pointerover", over);
    document.addEventListener("pointermove", move);
    document.addEventListener("focusin", focus);
    document.addEventListener("focusout", hide);
    document.addEventListener("pointerdown", press);
    document.addEventListener("click", activate);
    window.addEventListener("keydown", key, true);
    const scroll = (event: Event) => {
      if (!focusedHelp) {
        hide();
        return;
      }
      const { anchor, update } = focusedHelp;
      const pane = event.target instanceof Element ? event.target : null;
      if (pane && !pane.contains(anchor)) return;
      // Tab can focus the button before its pane scrolls it into view.
      const rect = anchor.getBoundingClientRect();
      const clip = pane?.getBoundingClientRect();
      if (
        !anchor.isConnected ||
        rect.bottom <= Math.max(0, clip?.top ?? 0) ||
        rect.top >= Math.min(window.innerHeight, clip?.bottom ?? window.innerHeight) ||
        rect.right <= Math.max(0, clip?.left ?? 0) ||
        rect.left >= Math.min(window.innerWidth, clip?.right ?? window.innerWidth)
      ) {
        hide();
      } else {
        update();
      }
    };
    window.addEventListener("scroll", scroll, true);
    return () => {
      changes?.disconnect();
      clearTimeout(timer);
      clearTimeout(leave);
      document.removeEventListener("pointerover", over);
      document.removeEventListener("pointermove", move);
      document.removeEventListener("focusin", focus);
      document.removeEventListener("focusout", hide);
      document.removeEventListener("pointerdown", press);
      document.removeEventListener("click", activate);
      window.removeEventListener("keydown", key, true);
      window.removeEventListener("scroll", scroll, true);
    };
  }, []);

  // Keep the tooltip on the preferred side when it fits. A toolbar above
  // a list can put tips above its buttons to keep the first row clickable.
  useLayoutEffect(() => {
    const el = box.current;
    if (!tip || !el) return;
    const w = el.offsetWidth;
    const h = el.offsetHeight;
    const above = tip.top - 6 - h;
    const below = tip.bottom + 6;
    const useAbove = above >= 8 && (tip.preferAbove || below + h + 8 > window.innerHeight);
    el.style.left = `${clampAxis((tip.left + tip.right) / 2 - w / 2, w, window.innerWidth)}px`;
    el.style.top = `${clampAxis(useAbove ? above : below, h, window.innerHeight)}px`;
  }, [tip]);

  if (!tip) return null;
  return createPortal(
    <div ref={box} className="tm-tooltip" role="tooltip">
      {tip.text}
      {tip.kbd ? <kbd>{tip.kbd}</kbd> : null}
    </div>,
    document.body,
  );
}
