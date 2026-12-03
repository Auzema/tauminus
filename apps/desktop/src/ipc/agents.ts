// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type AgentCapabilitiesView, commands, type HostFamilyView } from "./bindings.ts";

/**
 * The agent CLIs Tauminus knows and what it can use of each (spec 9.1-R5):
 * launch, status source, structured mode, resume and pre-tool hook. A
 * missing capability carries its reason; with the `process` source alone
 * the status stays Unknown. The launcher and Settings read it.
 */
export interface AgentsClient {
  /**
   * One row per agent, in the order the launcher lists them, for a host of
   * `family`. Without it (the host's OS is not known yet), a capability that
   * depends on the OS is `limited` with the condition.
   */
  capabilities(family?: HostFamilyView): Promise<AgentCapabilitiesView[]>;
}

export const tauriAgents: AgentsClient = {
  capabilities: (family) => commands.agentCapabilities(family ?? null),
};
