// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { IconButton } from "@/design/Button.tsx";
import { Search } from "@/design/icons.tsx";
import { useTabRefs } from "@/features/hosts/host-nodes.ts";
import { connectionOf } from "@/features/hosts/host-status.ts";
import { unlistedHosts } from "@/features/hosts/host-tree.ts";
import { PhoneHeader } from "./PhoneHeader.tsx";
import type { MainScreen, PhoneRoute } from "./phone-routes.ts";

const noSubscribe = () => () => {};

function HostsHeader({ shell }: { shell: Workbench }) {
  const state = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const links = useSyncExternalStore(shell.subscribe, () => shell.getState().hostLinks);
  const { tabRefs } = useTabRefs(shell);
  const saved = state.view.hosts;
  const unlisted = unlistedHosts(new Set(saved.map((host) => host.id)), tabRefs);
  // This computer is the first row. A deleted host with open tabs still has a row.
  const hosts = state.status === "ready" ? 1 + saved.length + unlisted.length : undefined;
  const savedConnections = saved.map((host) => connectionOf(links.get(host.id)));
  const connected =
    hosts !== undefined && savedConnections.every(Boolean)
      ? 1 +
        savedConnections.filter((connection) => connection?.kind === "connected").length +
        unlisted.filter((id) => connectionOf(links.get(id))?.kind === "connected").length
      : undefined;
  return (
    <PhoneHeader
      screen="Hosts"
      hosts={hosts}
      connected={connected}
      onAdd={() => shell.hostActions.addHost()}
    />
  );
}

function AgentsHeader({ shell }: { shell: Workbench }) {
  const state = useSyncExternalStore(shell.agentSessions?.subscribe ?? noSubscribe, () =>
    shell.agentSessions?.getSnapshot(),
  );
  const groups = state?.loaded && state.error === undefined ? state.groups : undefined;
  return <PhoneHeader screen="Agents" groups={groups} />;
}

export function PhoneScreenHeader({
  screen,
  shell,
  title,
  onSearch,
  onBack,
}: {
  screen: PhoneRoute;
  shell: Workbench;
  title: string;
  onSearch: () => void;
  onBack: (parent: MainScreen) => void;
}) {
  if (screen === "Hosts") return <HostsHeader shell={shell} />;
  if (screen === "Agents") return <AgentsHeader shell={shell} />;
  if (screen === "More") return <PhoneHeader screen={screen} />;
  const search = <IconButton label="Search commands" icon={<Search />} onClick={onSearch} />;
  return screen === "Terminal" ? (
    <PhoneHeader screen={screen} title={title || screen} trailing={search} />
  ) : (
    <PhoneHeader screen={screen} onBack={onBack} trailing={search} />
  );
}
