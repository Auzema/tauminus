// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useId } from "react";

import { ChevronRight } from "@/design/icons.tsx";
import { cx } from "@/design/cx.ts";

/**
 * The head of a sidebar region (Hosts, Agents): a small uppercase label with
 * a count that opens and closes the region, then the region's own actions.
 * Collapsing a region only hides its list; it closes nothing.
 */
export function RegionHead({
  label,
  count,
  open,
  onToggle,
  badge,
  children,
}: {
  label: string;
  /** How many rows the region holds; left out while it is unknown. */
  count?: number | undefined;
  open: boolean;
  onToggle: () => void;
  /** Shown after the count, inside the toggle: the Needs input count of Agents. */
  badge?: ReactNode;
  /** The region's actions, at the right edge. */
  children?: ReactNode;
}) {
  // The toggle is named by the region alone; its count and badge describe it.
  const detailId = useId();
  return (
    <div className="group/region flex min-h-(--tm-header-height) shrink-0 items-center gap-0.5 pr-1.5 pl-1.5">
      <h2 className="flex min-w-0 flex-1">
        <button
          type="button"
          aria-expanded={open}
          aria-label={label}
          aria-describedby={count !== undefined || badge ? detailId : undefined}
          onClick={onToggle}
          className="flex h-6 min-w-0 flex-1 items-center gap-1 rounded-(--tm-radius-sm) px-1 text-left text-xs font-semibold tracking-[0.06em] text-faint uppercase hover:text-muted"
        >
          <ChevronRight
            aria-hidden
            className={cx(
              "size-[13px] shrink-0 opacity-60 transition-transform group-hover/region:opacity-100",
              open && "rotate-90",
            )}
          />
          <span className="truncate font-mono">{label}</span>
          <span id={detailId} className="flex min-w-0 flex-1 items-center">
            {count !== undefined && (
              <span className="ml-1 font-mono font-normal tracking-normal tabular-nums">
                {count}
              </span>
            )}
            {badge}
          </span>
        </button>
      </h2>
      {children}
    </div>
  );
}
