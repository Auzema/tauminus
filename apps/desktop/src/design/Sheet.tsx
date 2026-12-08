// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useRef } from "react";
import { createPortal } from "react-dom";

import { IconButton } from "./Button.tsx";
import { cx } from "./cx.ts";
import { LAYER_ATTR, useModalFocus } from "./focus.ts";
import { Close } from "./icons.tsx";

export interface SheetProps {
  side?: "left" | "right" | "bottom";
  /** Accessible name. */
  label: string;
  onClose: () => void;
  children: ReactNode;
  className?: string;
}

/** A panel that slides in from an edge over a scrim: the host drawer on a narrow window, a side inspector. Same focus rules as Dialog. */
export function Sheet({ side = "left", label, onClose, children, className }: SheetProps) {
  const ref = useRef<HTMLDivElement>(null);
  useModalFocus(ref, { onEscape: onClose });
  return createPortal(
    <div
      className="tm-sheet-scrim"
      role="presentation"
      {...{ [LAYER_ATTR]: "" }}
      // A press on the scrim must not move focus to the page behind.
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) e.preventDefault();
      }}
      onPointerDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        ref={ref}
        className={cx("tm-sheet", `tm-sheet-${side}`, className)}
        role="dialog"
        aria-modal="true"
        aria-label={label}
        tabIndex={-1}
      >
        <IconButton label="Close" icon={<Close />} className="tm-sheet-close" onClick={onClose} />
        {children}
      </div>
    </div>,
    document.body,
  );
}
