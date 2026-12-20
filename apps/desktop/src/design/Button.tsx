// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ComponentPropsWithRef, type MouseEvent, type ReactNode, useId } from "react";

import { cx } from "./cx.ts";
import { describedBy, Reason } from "./reason.tsx";

/** Selector of the surfaces a busy mark must never sit on or inside. */
const TERMINAL_SURFACE = ".xterm, [data-terminal-surface]";

/**
 * The busy mark: an arc that turns by `transform` only, 16 px at most. Under
 * `prefers-reduced-motion: reduce` and `data-motion="reduced"` the CSS hides
 * the arc and shows a static mark instead. Never place it over or inside a
 * terminal pane; in development that logs an error.
 */
export function Spinner({ className }: { className?: string }) {
  return (
    <span
      ref={(el) => {
        if (import.meta.env.DEV && el?.closest(TERMINAL_SURFACE)) {
          console.error(
            "Spinner rendered inside a terminal surface; a busy mark never goes there.",
          );
        }
      }}
      className={cx("tm-spinner", className)}
      aria-hidden="true"
    >
      <svg className="tm-spinner-arc" viewBox="0 0 16 16" width="16" height="16">
        <circle cx="8" cy="8" r="6" />
      </svg>
      <svg className="tm-spinner-mark" viewBox="0 0 16 16" width="16" height="16">
        <circle cx="3.5" cy="8" r="1.25" />
        <circle cx="8" cy="8" r="1.25" />
        <circle cx="12.5" cy="8" r="1.25" />
      </svg>
    </span>
  );
}

type ButtonVariant = "primary" | "secondary" | "danger" | "ghost";

interface ButtonProps extends Omit<ComponentPropsWithRef<"button">, "disabled"> {
  variant?: ButtonVariant;
  size?: "md" | "sm";
  /** Work is running. The text stays; a mark shows beside it and clicks are ignored. */
  busy?: boolean;
  /**
   * Unavailable. The button stays visible and focusable (aria-disabled) so
   * its reason can show in the tooltip. Clicks do nothing.
   */
  disabled?: boolean;
  /** Why the button is unavailable. Shown in the tooltip and read as its description. */
  reason?: string;
  /** Leading icon; the busy mark takes its place while busy. */
  icon?: ReactNode;
  /** A shortcut shown inside the button and in its tooltip. */
  kbd?: string;
}

export function Button({
  variant = "secondary",
  size = "md",
  busy = false,
  disabled = false,
  reason,
  icon,
  kbd,
  className,
  children,
  onClick,
  type = "button",
  ...rest
}: ButtonProps) {
  const reasonId = useId();
  const inert = disabled || busy;
  const block = (e: MouseEvent<HTMLButtonElement>) => {
    if (inert) e.preventDefault();
    else onClick?.(e);
  };
  return (
    <>
      <button
        {...rest}
        type={type}
        className={cx(
          "tm-btn",
          `tm-btn-${variant}`,
          size === "sm" && "tm-btn-sm",
          busy && !icon && "tm-btn-busy-text",
          className,
        )}
        aria-disabled={inert || undefined}
        aria-busy={busy || undefined}
        aria-describedby={describedBy(
          rest["aria-describedby"],
          disabled && reason ? reasonId : undefined,
        )}
        data-reason={disabled ? reason : undefined}
        data-kbd={kbd}
        onClick={block}
      >
        {busy ? <Spinner /> : icon}
        <span className="tm-btn-text">{children}</span>
        {kbd ? <kbd className="tm-keycap">{kbd}</kbd> : null}
      </button>
      {disabled && reason ? <Reason id={reasonId}>{reason}</Reason> : null}
    </>
  );
}

interface IconButtonProps extends Omit<ComponentPropsWithRef<"button">, "disabled" | "aria-label"> {
  /** The accessible name and the tooltip text. Required: an icon has no text of its own. */
  label: string;
  icon: ReactNode;
  variant?: "ghost" | "danger";
  size?: "md" | "sm";
  disabled?: boolean;
  reason?: string;
  kbd?: string;
  pressed?: boolean;
}

export function IconButton({
  label,
  icon,
  variant = "ghost",
  size = "md",
  disabled = false,
  reason,
  kbd,
  pressed,
  className,
  onClick,
  type = "button",
  ...rest
}: IconButtonProps) {
  const reasonId = useId();
  return (
    <>
      <button
        {...rest}
        type={type}
        className={cx(
          "tm-icon-btn",
          variant === "danger" && "tm-icon-btn-danger",
          size === "sm" && "tm-icon-btn-sm",
          className,
        )}
        aria-label={label}
        aria-pressed={pressed}
        aria-disabled={disabled || undefined}
        aria-describedby={describedBy(
          rest["aria-describedby"],
          disabled && reason ? reasonId : undefined,
        )}
        data-reason={disabled ? reason : undefined}
        data-kbd={kbd}
        onClick={(e) => {
          if (disabled) e.preventDefault();
          else onClick?.(e);
        }}
      >
        {icon}
      </button>
      {disabled && reason ? <Reason id={reasonId}>{reason}</Reason> : null}
    </>
  );
}
