// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { MouseEvent } from "react";

import { IconButton } from "@/design/Button.tsx";
import { cx } from "@/design/cx.ts";
import { Close, Copy, Minus, Plus, WindowMaximize } from "@/design/icons.tsx";
import { type Platform, detectPlatform } from "@/features/keymap/keymap.ts";
import type {
  EffectiveCloseBehavior,
  MinimizeBehavior,
} from "@/features/settings-dialog/readers.ts";

/** A pointer click on window chrome keeps keyboard input in the current pane. */
function keepFocus(event: MouseEvent<HTMLButtonElement>) {
  if (event.button === 0) event.preventDefault();
}

interface WindowControlsProps {
  minimizeBehavior: MinimizeBehavior;
  closeBehavior: EffectiveCloseBehavior;
  maximized: boolean;
  onMinimize: () => void;
  onToggleMaximize: () => void;
  onClose: () => void;
  /** The device's platform; read from the user agent when not given. */
  platform?: Platform;
}

/** Tooltip and accessible label for the Minimize window control. */
function minimizeControlLabel(behavior: MinimizeBehavior): string {
  return behavior === "tray" ? "Minimize to tray" : "Minimize";
}

/** Tooltip and accessible label for the Close window control. */
function closeControlLabel(behavior: EffectiveCloseBehavior): string {
  if (behavior === "quit") return "Quit Tauminus";
  if (behavior === "minimize") return "Minimize";
  return "Close to tray";
}

/** Windows-style caption buttons: 46 px wide, the header's full height, square. */
const WINDOW_BUTTON = "h-full w-[46px] rounded-none text-muted [&_svg]:size-3.5";

/**
 * Window lifecycle controls (Minimize, Maximize/Restore, Close) whose tooltips
 * and accessible names always reflect the active setting in effect (spec 10-R11).
 */
export function WindowControls({
  minimizeBehavior,
  closeBehavior,
  maximized,
  onMinimize,
  onToggleMaximize,
  onClose,
  platform = detectPlatform(navigator.userAgent),
}: WindowControlsProps) {
  const maximizeLabel = maximized ? "Restore down" : "Maximize";
  if (platform === "mac") {
    // macOS: the three traffic lights at the title bar's left edge, close
    // first; their glyphs show while the pointer is over the group.
    return (
      <fieldset aria-label="Window" className="tm-traffic">
        <button
          type="button"
          className="tm-tl tm-tl-close"
          aria-label={closeControlLabel(closeBehavior)}
          data-tip={closeControlLabel(closeBehavior)}
          onClick={onClose}
        >
          <Close aria-hidden />
        </button>
        <button
          type="button"
          className="tm-tl tm-tl-min"
          aria-label={minimizeControlLabel(minimizeBehavior)}
          data-tip={minimizeControlLabel(minimizeBehavior)}
          onClick={onMinimize}
        >
          <Minus aria-hidden />
        </button>
        <button
          type="button"
          className="tm-tl tm-tl-zoom"
          aria-label={maximizeLabel}
          data-tip={maximizeLabel}
          onMouseDown={keepFocus}
          onClick={onToggleMaximize}
        >
          <Plus aria-hidden />
        </button>
      </fieldset>
    );
  }
  return (
    <fieldset
      aria-label="Window"
      className="relative z-1 m-0 ml-2 flex shrink-0 items-stretch self-stretch border-0 p-0 pointer-coarse:min-h-(--tm-touch-target)"
    >
      <IconButton
        className={WINDOW_BUTTON}
        label={minimizeControlLabel(minimizeBehavior)}
        icon={<Minus size={14} />}
        onClick={onMinimize}
      />
      <IconButton
        className={WINDOW_BUTTON}
        label={maximizeLabel}
        icon={maximized ? <Copy className="-scale-x-100" /> : <WindowMaximize />}
        onMouseDown={keepFocus}
        onClick={onToggleMaximize}
      />
      <IconButton
        className={cx(WINDOW_BUTTON, "hover:bg-close-hover! hover:text-on-primary!")}
        label={closeControlLabel(closeBehavior)}
        icon={<Close />}
        onClick={onClose}
      />
    </fieldset>
  );
}
