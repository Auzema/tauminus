// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ComponentProps } from "react";
import { cx } from "@/design/cx.ts";
import { FieldControl } from "@/design/Field.tsx";
import { Monitor, Server, TerminalMark } from "@/design/icons.tsx";
import { Select } from "@/design/Select.tsx";

/** The empty host ID denotes this computer. Options and eligibility belong to each tool. */
export function HostSelect({
  context,
  ...props
}: ComponentProps<typeof Select> & { context: "target" | "endpoint" }) {
  const target = context === "target";
  const Local = target ? Monitor : TerminalMark;
  const Icon = props.value ? Server : Local;
  return (
    <FieldControl icon={<Icon size={target ? 15 : 16} className={target ? "ms-px" : "-ms-px"} />}>
      <Select
        {...props}
        className={cx(
          "font-medium",
          target
            ? "grid grid-cols-[1fr_auto] ps-[34px]"
            : "gap-1.5 pe-[9px] pointer-fine:text-[length:var(--tm-fs-lg)]",
          props.className,
        )}
      />
    </FieldControl>
  );
}
