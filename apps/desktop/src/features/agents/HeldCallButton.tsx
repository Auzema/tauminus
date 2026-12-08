// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useRef, useState } from "react";
import { createPortal } from "react-dom";
import { useFlyout } from "@/features/sidebar/HostFlyout.tsx";
import type { ApprovalView } from "@/ipc/guard.ts";
import { approvalId } from "@/ipc/guard.ts";

interface Item {
  call: ApprovalView;
  name: string;
  host: string;
  project?: string | undefined;
}

export function HeldCallButton({
  items,
  open,
}: {
  items: Item[];
  open: (call: ApprovalView) => void;
}) {
  const [opener, setOpener] = useState<HTMLElement | null>(null);
  return (
    <>
      <button
        type="button"
        aria-haspopup="dialog"
        aria-expanded={!!opener}
        className="text-status-attention hover:underline"
        onClick={(event) => setOpener(opener ? null : event.currentTarget)}
      >
        {items.length} held tool {items.length === 1 ? "call" : "calls"}
      </button>
      {opener && (
        <HeldCallsPopover
          items={items}
          opener={opener}
          close={(refocus) => {
            setOpener(null);
            if (refocus) opener.focus();
          }}
          open={(call) => {
            setOpener(null);
            open(call);
          }}
        />
      )}
    </>
  );
}

function HeldCallsPopover({
  items,
  opener,
  close,
  open,
}: {
  items: Item[];
  opener: HTMLElement;
  close: (refocus: boolean) => void;
  open: (call: ApprovalView) => void;
}) {
  const ref = useRef<HTMLDialogElement>(null);
  useFlyout(ref, opener, close);
  return createPortal(
    <dialog
      ref={ref}
      open
      aria-label="Needs input"
      className="tm-flyout tm-status-flyout"
      tabIndex={-1}
      style={{ left: 0, top: 0, width: "min(320px, calc(100vw - 16px))", visibility: "hidden" }}
    >
      <h2 className="tm-flyout-head font-semibold">Needs input</h2>
      <ul className="tm-flyout-body">
        {items.map(({ call, name, host, project }) => (
          <li key={approvalId(call)}>
            <button
              type="button"
              data-flyout-row
              className="tm-flyout-row w-full flex-col items-start text-left"
              onClick={() => open(call)}
            >
              <span>{name} · Permission</span>
              <span className="text-xs text-muted">{project ? `${project} on ${host}` : host}</span>
            </button>
          </li>
        ))}
      </ul>
    </dialog>,
    document.body,
  );
}
