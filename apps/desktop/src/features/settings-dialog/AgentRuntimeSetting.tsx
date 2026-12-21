// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ComponentProps } from "react";

import { settingFromSpec } from "@/ipc/index.ts";

import { SettingRow } from "./SettingRow.tsx";
import { type AgentInventoryCheck, tmuxUnavailable } from "./use-agent-inventory.ts";

export function AgentRuntimeSetting({
  check,
  ssh,
  overridePlain,
  ...row
}: ComponentProps<typeof SettingRow> & {
  check: AgentInventoryCheck;
  ssh: boolean | undefined;
  overridePlain: () => void;
}) {
  const id = row.host?.id;
  // App scope: the value SSH hosts inherit. This computer has no runtime to choose.
  if (id === undefined) return <SettingRow {...row} />;
  if (ssh === false) {
    return <p className="tm-set-note">Agent sessions on saved hosts require an SSH connection.</p>;
  }
  if (row.offline && !check.inventory?.probes.length) return <SettingRow {...row} />;
  const reason = check.error ?? tmuxUnavailable(check.inventory);
  const entry = reason
    ? {
        ...row.entry,
        description: `${row.entry.description} ${reason}`,
        unavailableOptions: { tmux: reason },
      }
    : row.entry;
  const inheritedTmux = row.view && settingFromSpec(row.view.value) === "tmux";
  return (
    <SettingRow
      {...row}
      entry={entry}
      {...(inheritedTmux && reason
        ? { overrideLabel: "Use foreground terminal", onOverride: overridePlain }
        : {})}
    />
  );
}
