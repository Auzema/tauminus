// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { IconButton } from "@/design/Button.tsx";
import { Close, Copy, Minus, Square } from "@/design/icons.tsx";
import type {
  EffectiveCloseBehavior,
  MinimizeBehavior,
} from "@/features/settings-dialog/readers.ts";

interface WindowControlsProps {
  minimizeBehavior: MinimizeBehavior;
  closeBehavior: EffectiveCloseBehavior;
  maximized: boolean;
  onMinimize: () => void;
  onToggleMaximize: () => void;
  onClose: () => void;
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
}: WindowControlsProps) {
  return (
    <fieldset
      aria-label="Window"
      className="relative z-1 m-0 ml-1 flex shrink-0 self-stretch border-0 p-0 pointer-coarse:min-h-(--tm-touch-target) [&>button]:h-full [&>button]:w-[46px] [&>button]:rounded-none"
    >
      <IconButton
        label={minimizeControlLabel(minimizeBehavior)}
        icon={<Minus size={14} />}
        onClick={onMinimize}
      />
      <IconButton
        label={maximized ? "Restore down" : "Maximize"}
        icon={maximized ? <Copy size={14} className="-scale-x-100" /> : <Square size={14} />}
        onClick={onToggleMaximize}
      />
      <IconButton
        label={closeControlLabel(closeBehavior)}
        variant="danger"
        icon={<Close size={14} />}
        onClick={onClose}
      />
    </fieldset>
  );
}
