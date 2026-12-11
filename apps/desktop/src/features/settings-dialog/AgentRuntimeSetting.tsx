// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ComponentProps } from "react";

import { installedNow, readPreflight } from "@/features/hosts/add-host-environment.ts";
import { type InventoryView, settingFromSpec } from "@/ipc/index.ts";

import { SettingRow } from "./SettingRow.tsx";
import type { AgentInventoryCheck } from "./use-agent-inventory.ts";

function tmuxUnavailable(inventory: InventoryView): string | undefined {
  const facts = readPreflight(inventory);
  if (facts.os && /windows/iu.test(facts.os))
    return "tmux agent sessions require a POSIX SSH host.";
  const failed = inventory.probes.find(
    (probe) => probe.group === "runtimes" && probe.status === "failed",
  );
  if (failed) return failed.reason || "The host runtime check failed.";
  const tmux = installedNow(facts, "tmux");
  if (tmux) {
    if (
      !tmux.version?.trim() ||
      inventory.tmuxControl.reason === "tmux version check is unavailable"
    ) {
      return "Check the tmux version in Host tools.";
    }
    return undefined;
  }
  return (
    facts.tmuxUpdateReason ??
    facts.tmuxCheckReason ??
    (facts.runtimesUnchecked
      ? "Check this host in Host tools to see whether tmux is available."
      : "The host check found no tmux installation.")
  );
}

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
  if (id === undefined) {
    return (
      <>
        <div className="tm-set-row">
          <div className="tm-set-text">
            <span className="tm-set-label">Local agent sessions</span>
            <p className="tm-set-desc">
              On this computer, agents run in the foreground terminal. Closing the terminal ends the
              agent process.
            </p>
          </div>
          <span>Plain PTY</span>
        </div>
        <SettingRow {...row} />
      </>
    );
  }
  if (ssh === false) {
    return <p className="tm-set-note">Agent sessions on saved hosts require an SSH connection.</p>;
  }
  const reason =
    check.error ??
    (check.inventory
      ? tmuxUnavailable(check.inventory)
      : "Check this host in Host tools to see whether tmux is available.");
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
