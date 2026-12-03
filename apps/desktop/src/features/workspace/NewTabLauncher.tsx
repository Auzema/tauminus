// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useMemo, useState, useSyncExternalStore } from "react";

import { type AppShell, type TabPlace, launcherConnection, launcherSpecFor } from "@/app/shell.ts";
import { AsksInput, RemoteMark, Settings, TerminalMark } from "@/design/icons.tsx";
import { Menu, type MenuItem } from "@/design/Menu.tsx";
import { THIS_COMPUTER } from "@/features/hosts/host-nodes.ts";
import { LOCAL_SETTINGS_HOST } from "@/features/settings-dialog/catalog.ts";
import type { LocalShellView } from "@/ipc/index.ts";

const LOGIN: LocalShellView = { name: "Login shell", default: true };
const LOGIN_ONLY = [LOGIN];

export function NewTabLauncher({
  shell,
  launcher: { opener, place, menuId },
}: {
  shell: AppShell;
  launcher: { opener: HTMLElement; place: TabPlace; menuId: string | undefined };
}) {
  const hosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const projects = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const { tabs } = useSyncExternalStore(shell.workspace.subscribe, shell.workspace.getSnapshot);
  const [shells, setShells] = useState<readonly LocalShellView[]>(LOGIN_ONLY);

  useEffect(() => {
    if (place.host !== null || !shell.localShells) return undefined;
    let current = true;
    shell.localShells().then(
      (local) => {
        if (current && local.length > 0) setShells(local);
      },
      () => {},
    );
    return () => {
      current = false;
    };
  }, [shell, place.host]);

  const terminals = useMemo(
    () => (place.host === null ? [] : shell.hostTerminals(place.host, tabs)),
    [shell, place.host, tabs],
  );
  const subscribe = useCallback(
    (listener: () => void) => {
      const stops = terminals.map((terminal) => terminal.subscribe(listener));
      return () => {
        for (const stop of stops) stop();
      };
    },
    [terminals],
  );
  const connection = useSyncExternalStore(subscribe, () => launcherConnection(terminals));
  const host = hosts.view.hosts.find((entry) => entry.id === place.host);
  const project = projects.projects.find(
    (entry) => entry.id === place.project && entry.host === place.host,
  );
  const label =
    place.host === null ? THIS_COMPUTER : (host?.label ?? place.hostLabel ?? "Saved host");
  const remoteSpec = host ? launcherSpecFor(host, project) : "The saved host is unavailable";
  const remoteReason =
    place.host === null
      ? undefined
      : connection !== "connected"
        ? `${label} is ${connection}`
        : place.project !== null && !project
          ? "The project is unavailable"
          : typeof remoteSpec === "string"
            ? remoteSpec
            : undefined;
  const remoteName =
    host?.protocol === "telnet"
      ? "Telnet"
      : host?.protocol === "mosh"
        ? "Mosh"
        : host?.joinsTmux || host?.tmuxTabs
          ? "tmux"
          : LOGIN.name;
  const usesHostFolder =
    project !== undefined &&
    typeof remoteSpec !== "string" &&
    (remoteSpec.kind !== "host" || remoteSpec.project === undefined);
  const defaultHint = usesHostFolder ? "default. The host chooses the working folder." : "default";
  const options = place.host === null ? shells : [{ name: remoteName, default: true }];

  const terminalsGroup = options.map((option): MenuItem => {
    const row: MenuItem = { label: option.name, icon: <TerminalMark /> };
    if (option.default) row.hint = defaultHint;
    if (remoteReason) row.reason = remoteReason;
    else row.run = () => shell.launchShell(place, option.default ? undefined : option.name);
    return row;
  });
  const settings: MenuItem = {
    label: "Host settings",
    icon: <Settings />,
    ...(shell.settings.available && (place.host === null || host)
      ? {
          run: () =>
            shell.settings.open({ group: "terminal", host: place.host ?? LOCAL_SETTINGS_HOST }),
        }
      : {
          reason: shell.settings.available
            ? `${label} is unavailable`
            : "Settings are not available in this window",
        }),
  };

  return (
    <Menu
      {...(menuId === undefined ? {} : { id: menuId })}
      x={0}
      y={0}
      opener={opener}
      anchored
      refocusOnOutside
      focusDisabled
      label="New tab"
      heading={
        <>
          <p>{label}</p>
          <p className="truncate font-mono text-xs font-normal text-muted" title={project?.path}>
            {project?.path || project?.name || (place.host === null ? "Home" : "No project")}
          </p>
        </>
      }
      groups={[
        { label: "Terminal", items: terminalsGroup },
        {
          label: "Coding agents",
          items: [
            {
              label: "Start a coding agent",
              icon: <AsksInput />,
              reason: "Coding agents arrive with M5-07",
            },
          ],
        },
        {
          label: "Preview & settings",
          items: [
            {
              label: "Web preview",
              icon: <RemoteMark />,
              reason: "Web preview arrives with M8-11",
            },
            settings,
          ],
        },
      ]}
      onClose={(refocus) => shell.closeTabLauncher(refocus)}
    />
  );
}
