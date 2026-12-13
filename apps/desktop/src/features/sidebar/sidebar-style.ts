// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

const ROW =
  "h-[30px] min-w-0 justify-start gap-1.5 rounded-sm border-0 px-2 text-[13px] font-normal text-text-2 hover:text-foreground pointer-coarse:h-10 [&>kbd]:hidden [&>svg]:size-[15px]";

/**
 * A row of the sidebar's bottom list (Host tools, Settings): full width,
 * icon first. The row hides a shortcut; give the button a data-tip so its
 * tooltip shows the key, as the rail does.
 */
export const SIDEBAR_ROW = `${ROW} w-full shrink-0`;

/** The last row, Add host, which shares its line with the sidebar's More button. */
export const SIDEBAR_ROW_FILL = `${ROW} flex-1`;
