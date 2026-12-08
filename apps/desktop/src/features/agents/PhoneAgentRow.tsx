// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type PointerEvent, type ReactNode, useEffect, useRef, useState } from "react";
import { IconButton } from "@/design/Button.tsx";
import { More } from "@/design/icons.tsx";
import type { MenuItem } from "@/design/Menu.tsx";
import { Sheet } from "@/design/Sheet.tsx";
import "./phone-agent-row.css";

const ACTION_WIDTH = 84;
interface Press {
  id: number;
  x: number;
  y: number;
  timer: number;
}

interface PhoneAgentRowProps {
  session: string;
  items: ReadonlyArray<MenuItem | "sep">;
  sheetOpen: boolean;
  onSheetChange: (open: boolean) => void;
  read: MenuItem;
  readSwipeLabel: "Read" | "Unread";
  cancel: MenuItem;
  children: ReactNode;
}

/** The phone list uses the same actions and disabled reasons as the desktop row. */
export function PhoneAgentRow({
  session,
  items,
  sheetOpen,
  onSheetChange,
  read,
  readSwipeLabel,
  cancel,
  children,
}: PhoneAgentRowProps) {
  const [offset, setOffset] = useState(0);
  const press = useRef<Press | null>(null);
  const suppressClick = useRef(false);

  function reset() {
    if (press.current) window.clearTimeout(press.current.timer);
    press.current = null;
    setOffset(0);
  }

  useEffect(
    () => () => {
      if (press.current) window.clearTimeout(press.current.timer);
    },
    [],
  );

  function start(event: PointerEvent<HTMLDivElement>) {
    if (!event.isPrimary || event.button !== 0) return;
    reset();
    suppressClick.current = false;
    const button = event.target instanceof Element ? event.target.closest("button") : null;
    button?.setPointerCapture(event.pointerId);
    press.current = {
      id: event.pointerId,
      x: event.clientX,
      y: event.clientY,
      timer: window.setTimeout(() => {
        suppressClick.current = true;
        reset();
        onSheetChange(true);
      }, 400),
    };
  }

  function move(event: PointerEvent<HTMLDivElement>) {
    const p = press.current;
    if (!p || p.id !== event.pointerId) return;
    const dx = event.clientX - p.x;
    if (Math.abs(event.clientY - p.y) >= 10) {
      suppressClick.current = true;
      reset();
    } else if (Math.abs(dx) >= 12 || suppressClick.current) {
      window.clearTimeout(p.timer);
      suppressClick.current = true;
      setOffset(
        dx > 0
          ? read.run
            ? Math.min(dx, ACTION_WIDTH)
            : 0
          : cancel.run
            ? Math.max(dx, -ACTION_WIDTH)
            : 0,
      );
    }
  }

  function finish(event: PointerEvent<HTMLDivElement>) {
    const p = press.current;
    if (!p || p.id !== event.pointerId) return;
    const dx = event.clientX - p.x;
    const isSwipe = Math.abs(dx) > ACTION_WIDTH / 2;
    const vertical = Math.abs(event.clientY - p.y) >= 10;
    reset();
    // Browsers can coalesce moves before pointerup. A short drag still consumes
    // the subsequent click, even when it falls short of the action threshold.
    if (vertical || Math.abs(dx) >= 12) suppressClick.current = true;
    if (isSwipe && !vertical) (dx > 0 ? read : cancel).run?.();
  }

  return (
    <li className="tm-phone-agent-row">
      {offset !== 0 && (
        <span
          aria-hidden="true"
          className={offset > 0 ? "tm-agent-swipe-read" : "tm-agent-swipe-cancel"}
        >
          {offset > 0 ? readSwipeLabel : "Cancel"}
        </span>
      )}
      <div
        className="tm-agent-row-front"
        style={{ transform: offset ? `translateX(${offset}px)` : undefined }}
      >
        <div
          className="tm-agent-row-touch"
          onPointerDown={start}
          onPointerMove={move}
          onPointerUp={finish}
          onPointerCancel={reset}
          onPointerLeave={(event) => {
            if (
              press.current?.id === event.pointerId &&
              !(event.target instanceof Element && event.target.hasPointerCapture(event.pointerId))
            ) {
              suppressClick.current = true;
              reset();
            }
          }}
          onContextMenu={(event) => {
            event.preventDefault();
            reset();
            suppressClick.current = true;
            onSheetChange(true);
          }}
          onClickCapture={(event) => {
            if (event.detail !== 0 && suppressClick.current) {
              event.preventDefault();
              event.stopPropagation();
            }
            suppressClick.current = false;
          }}
        >
          {children}
        </div>
        <IconButton
          label={`Actions for ${session}`}
          icon={<More />}
          aria-haspopup="dialog"
          aria-expanded={sheetOpen}
          onClick={() => onSheetChange(true)}
        />
      </div>
      {sheetOpen && (
        <Sheet
          label={`Actions for ${session}`}
          className="tm-agent-action-sheet"
          onClose={() => onSheetChange(false)}
        >
          <h2>{session}</h2>
          {items.map((item) =>
            item === "sep" ? (
              <hr key="sep" />
            ) : (
              <button
                key={item.label}
                type="button"
                data-danger={item.danger || undefined}
                aria-disabled={!item.run || undefined}
                onClick={() => {
                  if (item.run) {
                    onSheetChange(false);
                    item.run();
                  }
                }}
              >
                {item.icon}
                <span>
                  {item.label}
                  {item.reason && <small>{item.reason}</small>}
                </span>
              </button>
            ),
          )}
        </Sheet>
      )}
    </li>
  );
}
