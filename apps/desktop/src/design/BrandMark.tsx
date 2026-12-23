// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { CSSProperties, ReactNode } from "react";

import { type Mark, agentMark, productMark, shellMark } from "./brand.ts";
import { TerminalMark } from "./icons.tsx";
import { cx } from "./cx.ts";

interface BrandMarkProps {
  mark: Mark;
  /** Width and height in px; 16 like every icon. */
  size?: number | undefined;
  className?: string | undefined;
  "data-icon"?: string | undefined;
}

/**
 * A vendor mark from the registry in brand.ts, hidden from assistive
 * technology like every icon: the row or button around it carries the name.
 * A colored mark loads as an image; a one-color mark paints through a mask
 * in its --tm-mark-* token or the text color.
 */
export function BrandMark({ mark, size = 16, className, ...rest }: BrandMarkProps) {
  if (!mark.mono) {
    return (
      <img
        src={mark.src}
        alt=""
        aria-hidden="true"
        width={size}
        height={size}
        draggable={false}
        data-mark={mark.label}
        className={cx("tm-mark", className)}
        {...rest}
      />
    );
  }
  const style = {
    width: size,
    height: size,
    "--tm-mark-src": `url("${mark.src}")`,
    ...(mark.tone && { "--tm-mark-tone": `var(--tm-mark-${mark.tone})` }),
  } as CSSProperties;
  return (
    <span
      aria-hidden="true"
      data-mark={mark.label}
      className={cx("tm-mark tm-mark-mono", className)}
      style={style}
      {...rest}
    />
  );
}

/**
 * An agent CLI's mark, by the name the agents list shows (`cliName`), or
 * `fallback` for a CLI without one.
 */
export function AgentIcon({
  agent,
  fallback,
  size,
  className,
}: {
  agent: string | undefined;
  fallback: ReactNode;
  size?: number | undefined;
  className?: string | undefined;
}) {
  const mark = agentMark(agent);
  if (!mark) return fallback;
  return <BrandMark mark={mark} size={size} className={className} />;
}

/** A catalog product's icon by its stable id, else `fallback`. */
export function ProductIcon({
  product,
  fallback,
  size,
  className,
}: {
  product: string | undefined;
  fallback: ReactNode;
  size?: number | undefined;
  className?: string | undefined;
}) {
  const mark = productMark(product);
  if (!mark) return fallback;
  return <BrandMark mark={mark} size={size} className={className} />;
}

const TERMINAL = <TerminalMark />;

/**
 * A shell's icon, by its program path or a terminal title: the PowerShell
 * mark for PowerShell, else `fallback` (the terminal icon by default).
 */
export function ShellIcon({
  name,
  fallback = TERMINAL,
  size,
  className,
}: {
  name: string | undefined;
  fallback?: ReactNode;
  size?: number | undefined;
  className?: string | undefined;
}) {
  const mark = shellMark(name);
  if (!mark) return fallback;
  return <BrandMark mark={mark} size={size} className={className} />;
}
