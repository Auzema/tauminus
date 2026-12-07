// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { GroupView, HostView } from "@/ipc/index.ts";

type AssignmentHost = Pick<HostView, "id" | "label" | "group" | "settings" | "protocol">;

export function indexAssignments(
  hosts: readonly AssignmentHost[],
  groups: readonly GroupView[],
  connectionIdentity: (host: string) => string | null | undefined,
) {
  const groupById = new Map(groups.map((group) => [group.id, group]));
  const inherited = new Map<string, string | undefined>();
  for (const group of groups) {
    let id: string | null = group.id;
    const path: string[] = [];
    while (id && !inherited.has(id)) {
      const current = groupById.get(id);
      if (!current) break;
      // Mark the visit before following the parent so a cycle also terminates.
      const identity = current.settings.identity || undefined;
      inherited.set(id, identity);
      if (identity) break;
      path.push(id);
      id = current.parent;
    }
    const identity = id ? inherited.get(id) : undefined;
    for (const child of path) inherited.set(child, identity);
  }

  const identityByHost = new Map<string, string>();
  const labelsByIdentity = new Map<string, string[]>();
  let complete = true;
  for (const host of hosts) {
    if (host.protocol === "telnet") continue;
    const identity =
      host.settings.identity ||
      (host.group && inherited.get(host.group)) ||
      connectionIdentity(host.id);
    if (identity === null) complete = false;
    if (!identity) continue;
    identityByHost.set(host.id, identity);
    const labels = labelsByIdentity.get(identity);
    if (labels) labels.push(host.label);
    else labelsByIdentity.set(identity, [host.label]);
  }
  return { identityByHost, labelsByIdentity, complete };
}
