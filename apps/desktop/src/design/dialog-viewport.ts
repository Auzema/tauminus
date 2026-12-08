// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type RefObject, useLayoutEffect } from "react";

/** A software keyboard can resize or pan the visual viewport without resizing the layout viewport. */
export function useDialogViewport(
  ref: RefObject<HTMLDivElement | null>,
  onCompactChange?: (compact: boolean) => void,
) {
  useLayoutEffect(() => {
    const scrim = ref.current;
    if (!scrim) return undefined;
    const viewport = window.visualViewport;
    let frame = 0;
    const reveal = () => {
      onCompactChange?.(scrim.clientWidth < 640 || scrim.clientHeight < 560);
      cancelAnimationFrame(frame);
      frame = requestAnimationFrame(() => {
        const field = document.activeElement;
        if (
          (scrim.clientWidth < 640 || scrim.clientHeight < 560) &&
          field instanceof HTMLElement &&
          field.closest(".tm-scrim") === scrim &&
          field.matches("input, textarea, select, [contenteditable=true]") &&
          field.closest(".tm-dialog-body")
        ) {
          // Scroll only overflow ancestors inside this modal. Scrolling the
          // whole document here can undo the keyboard's viewport pan.
          let parent = field.parentElement;
          while (parent && parent !== scrim) {
            if (
              parent.scrollHeight > parent.clientHeight &&
              /auto|scroll/.test(getComputedStyle(parent).overflowY)
            ) {
              const box = field.getBoundingClientRect();
              const area = parent.getBoundingClientRect();
              if (box.bottom > area.top + parent.clientTop + parent.clientHeight)
                parent.scrollTop += box.bottom - area.top - parent.clientTop - parent.clientHeight;
              else if (box.top < area.top + parent.clientTop)
                parent.scrollTop += box.top - area.top - parent.clientTop;
            }
            parent = parent.parentElement;
          }
        }
      });
    };
    const measure = () => {
      // Pinch zoom belongs to the browser. Keep the layout viewport intact while zoomed.
      if (viewport && viewport.scale === 1) {
        const bottom = Math.max(0, window.innerHeight - viewport.offsetTop - viewport.height);
        scrim.style.setProperty("--tm-visual-top", `${viewport.offsetTop}px`);
        scrim.style.setProperty("--tm-visual-bottom", `${bottom}px`);
      } else {
        scrim.style.removeProperty("--tm-visual-top");
        scrim.style.removeProperty("--tm-visual-bottom");
      }
      reveal();
    };
    const observer = new ResizeObserver(reveal);
    observer.observe(scrim);
    measure();
    viewport?.addEventListener("resize", measure);
    viewport?.addEventListener("scroll", measure);
    window.addEventListener("resize", measure);
    scrim.addEventListener("focusin", reveal);
    return () => {
      cancelAnimationFrame(frame);
      observer.disconnect();
      viewport?.removeEventListener("resize", measure);
      viewport?.removeEventListener("scroll", measure);
      window.removeEventListener("resize", measure);
      scrim.removeEventListener("focusin", reveal);
    };
  }, [ref, onCompactChange]);
}
