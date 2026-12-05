// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { IconButton } from "@/design/Button.tsx";
import { Close, Maximize, Minus, Restore } from "@/design/icons.tsx";
import type {
  EffectiveCloseBehavior,
  MinimizeBehavior,
} from "@/features/settings-dialog/readers.ts";

export interface WindowControlsProps {
  minimizeBehavior: MinimizeBehavior;
  closeBehavior: EffectiveCloseBehavior;
  maximized: boolean;
  onMinimize: () => void;
  onToggleMaximize: () => void;
  onClose: () => void;
}

/** Tooltip and accessible label for the Minimize window control. */
export function minimizeControlLabel(behavior: MinimizeBehavior): string {
  return behavior === "tray" ? "Minimize to tray" : "Minimize";
}

/** Tooltip and accessible label for the Close window control. */
export function closeControlLabel(behavior: EffectiveCloseBehavior): string {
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
      className="m-0 ml-1 flex shrink-0 items-center gap-0.5 border-0 p-0"
    >
      <IconButton
        label={minimizeControlLabel(minimizeBehavior)}
        icon={<Minus />}
        onClick={onMinimize}
      />
      <IconButton
        label={maximized ? "Restore down" : "Maximize"}
        icon={maximized ? <Restore /> : <Maximize />}
        onClick={onToggleMaximize}
      />
      <IconButton label={closeControlLabel(closeBehavior)} icon={<Close />} onClick={onClose} />
    </fieldset>
  );
}
