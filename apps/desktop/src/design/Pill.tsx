// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ReactNode } from "react";

import { Spinner } from "./Button.tsx";
import { cx } from "./cx.ts";

export type PillTone = "neutral" | "ok" | "warn" | "err" | "prod" | "busy";

/**
 * A small status label. The text always says the state, so colour is never
 * the only signal. A busy pill shows the busy mark beside its text, for
 * example the Saving pill in an editor header.
 */
export function Pill({
  tone = "neutral",
  icon,
  tip,
  children,
  className,
}: {
  tone?: PillTone;
  icon?: ReactNode;
  /** Supplementary context. Keep the status visible in the label. */
  tip?: string;
  children: ReactNode;
  className?: string;
}) {
  return (
    <span
      data-tip={tip}
      className={cx("tm-pill", tone !== "neutral" && `tm-pill-${tone}`, className)}
    >
      {tone === "busy" ? <Spinner /> : icon}
      {children}
    </span>
  );
}
