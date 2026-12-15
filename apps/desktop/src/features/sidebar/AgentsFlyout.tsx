// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Agents flyout beside the rail's Agents button: a non-modal dialog that
// lists the same groups and rows as the sidebar region, with the Needs input
// count in its head and a Pin button when the tree can show the Agents
// region. Its placement, focus and close behaviour come from
// `useFlyout`, shared with `HostFlyout`.

import { useRef, useSyncExternalStore } from "react";
import { createPortal } from "react-dom";

import { IconButton } from "@/design/Button.tsx";
import { PanelLeft } from "@/design/icons.tsx";
import type { Workbench } from "@/app/workbench.ts";
import { AgentsList, type OpenRow } from "@/features/agents/AgentsRegion.tsx";
import { inputCountLabel } from "@/features/agents/agents-list.ts";
import type { AgentsStore } from "@/features/agents/agents-store.ts";

import { FLYOUT_WIDTH, useFlyout } from "./HostFlyout.tsx";

interface AgentsFlyoutProps {
  store: AgentsStore;
  shell: Workbench;
  /** The rail button that opened it: the flyout sits beside it and gives it focus back. */
  opener: HTMLElement;
  /** Opens a row; a successful open closes the flyout through the owner's dismiss. */
  open: (target: OpenRow) => void;
  /** The key of the row being opened, so its line shows "Attaching…". */
  opening: string | null;
  /** How many sessions are waiting for input, shown in the head when above 0. */
  needsInput: number;
  /** Shows the full sidebar with the Agents region expanded, then closes. */
  onPin: () => void;
  /** `refocus` is true when focus should go back to the opener. */
  onClose: (refocus: boolean) => void;
  /** Called when the flyout goes away while it holds focus and nothing took it. */
  onFocusLost?: () => void;
}

/**
 * The Agents sessions of every host beside the rail button (spec 7.4-R6). It
 * shows no search and no filter (9.2); a row opens its session, and a row's
 * menu is a portal outside the dialog, so using it keeps the flyout open.
 */
export function AgentsFlyout({
  store,
  shell,
  opener,
  open,
  opening,
  needsInput,
  onPin,
  onClose,
  onFocusLost,
}: AgentsFlyoutProps) {
  const ref = useRef<HTMLDialogElement>(null);
  const menuId = useFlyout(ref, opener, onClose, onFocusLost);
  const canPin = useSyncExternalStore(
    shell.settings.subscribeApp,
    () => shell.settings.agentsRegion,
  );

  return createPortal(
    // Shown without a backdrop: the rail and the work area stay usable.
    <dialog
      ref={ref}
      open
      aria-label="Agent sessions on all hosts"
      className="tm-flyout"
      tabIndex={-1}
      style={{ left: 0, top: 0, width: FLYOUT_WIDTH, visibility: "hidden" }}
    >
      <div className="tm-flyout-head">
        <strong className="min-w-0 flex-1 truncate">Agents</strong>
        {needsInput > 0 && (
          <span className="shrink-0 text-[12px] text-faint">{inputCountLabel(needsInput)}</span>
        )}
        {canPin && (
          <IconButton size="sm" label="Pin sidebar open" icon={<PanelLeft />} onClick={onPin} />
        )}
      </div>
      <div className="tm-flyout-body">
        <AgentsList store={store} shell={shell} open={open} opening={opening} menuId={menuId} />
      </div>
    </dialog>,
    document.body,
  );
}
