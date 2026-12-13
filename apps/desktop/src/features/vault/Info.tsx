// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useId } from "react";

import { Info as InfoIcon } from "@/design/icons.tsx";

/**
 * A small (i) whose tooltip holds an explanation, so the page keeps to short
 * labels. It takes focus, which shows the tooltip at once, and reads the
 * text out as its description.
 */
export function Info({ label, text }: { label: string; text: string }) {
  const id = useId();
  return (
    <>
      <button
        type="button"
        className="tm-keys-info"
        aria-label={label}
        aria-describedby={id}
        data-tip={text}
      >
        <InfoIcon />
      </button>
      <span id={id} className="tm-sr">
        {text}
      </span>
    </>
  );
}
