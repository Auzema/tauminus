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
  // Menus and listboxes print a reason beside the item; no second copy.
  if (el.closest('[role="menu"],[role="listbox"]')) return null;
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
    const hide = () => {
      if (!armed) return;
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
      const open = () => {
        const text = tooltipText(el);
        if (text === null) {
          armed = false;
          return;
        }
        const r = el.getBoundingClientRect();
        visible = true;
        setTip({
          text,
          kbd: el.dataset["kbd"],
          left: r.left,
          right: r.right,
          top: r.top,
          bottom: r.bottom,
        });
      };
      if (delay === 0) open();
      else timer = setTimeout(open, delay);
    };
    const over = (e: PointerEvent) => {
      if (e.pointerType === "touch") return;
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
    const focus = (e: FocusEvent) => {
      const el = target(e.target);
      if (el && e.target instanceof Element && e.target.matches(":focus-visible")) show(el, 0);
      else hide();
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
    document.addEventListener("focusin", focus);
    document.addEventListener("focusout", hide);
    document.addEventListener("pointerdown", hide);
    window.addEventListener("keydown", key, true);
    window.addEventListener("scroll", hide, true);
    return () => {
      clearTimeout(timer);
      clearTimeout(leave);
      document.removeEventListener("pointerover", over);
      document.removeEventListener("focusin", focus);
      document.removeEventListener("focusout", hide);
      document.removeEventListener("pointerdown", hide);
      window.removeEventListener("keydown", key, true);
      window.removeEventListener("scroll", hide, true);
    };
  }, []);

  // Place the tooltip centred under its anchor, above when the window has no
  // room below, and 8 px inside the window. Constant work per show.
  useLayoutEffect(() => {
    const el = box.current;
    if (!tip || !el) return;
    const w = el.offsetWidth;
    const h = el.offsetHeight;
    const below = tip.bottom + 6 + h + 8 <= window.innerHeight || tip.top - 6 - h < 8;
    el.style.left = `${clampAxis((tip.left + tip.right) / 2 - w / 2, w, window.innerWidth)}px`;
    el.style.top = `${clampAxis(below ? tip.bottom + 6 : tip.top - 6 - h, h, window.innerHeight)}px`;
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
