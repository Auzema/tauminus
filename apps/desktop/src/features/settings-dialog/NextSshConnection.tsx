// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { settingFromSpec, type HostView, type GroupView, type SettingView } from "@/ipc/index.ts";

function source(
  host: HostView,
  groups: readonly GroupView[],
  field: "identity" | "jump",
  fallback: SettingView | undefined,
) {
  const assigned = (settings: HostView["settings"]) =>
    field === "identity"
      ? settings.identity != null
      : settings.route != null || settings.jumps != null;
  if (assigned(host.settings)) return "Host";
  const seen = new Set<string>();
  const byId = new Map(groups.map((g) => [g.id, g]));
  let parent = host.group;
  while (parent) {
    const group = byId.get(parent);
    if (!group || seen.has(parent)) return "Unknown";
    if (assigned(group.settings)) return "Group · " + group.name;
    seen.add(parent);
    parent = group.parent;
  }
  return fallback?.source === "host"
    ? "Host default"
    : fallback?.source === "app"
      ? "App default"
      : fallback
        ? "Default"
        : "Unknown";
}

export function NextSshConnection({
  shell,
  host,
  views,
}: {
  shell: Workbench;
  host: string;
  views: readonly SettingView[];
}) {
  const { view } = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const vault = useSyncExternalStore(shell.vault.subscribe, shell.vault.getSnapshot);
  const saved = view.hosts.find((item) => item.id === host);
  const jump = views.find((v) => v.id === "connections.jump");
  const identity = views.find((v) => v.id === "connections.identity");
  const revision = JSON.stringify([
    view.revision,
    jump && settingFromSpec(jump.value),
    identity && settingFromSpec(identity.value),
  ]);
  const [result, setResult] = useState<{
    revision: string;
    vault: typeof vault;
    values: [string, string];
  }>();
  useEffect(() => {
    if (saved?.protocol !== "ssh") return undefined;
    let active = true;
    const finish = (values: [string, string]) => {
      if (active) setResult({ revision, vault, values });
    };
    const unknown = () => finish(["Unknown", "Unknown"]);
    const request = shell.hosts.connectionPreview(host);
    if (request) void request.then(finish, unknown);
    else unknown();
    return () => {
      active = false;
    };
  }, [host, revision, saved, shell, vault]);
  if (saved?.protocol !== "ssh") return null;
  const values =
    result?.revision === revision && result.vault === vault ? result.values : undefined;
  return (
    <section aria-label="Next SSH connection" className="tm-set-block">
      <h3 className="tm-set-label">Next SSH connection</h3>
      <div aria-live="polite">
        <div className="tm-set-row">
          <span>Route</span>
          <span>
            {values?.[0] ?? "Checking…"} · {source(saved, view.groups, "jump", jump)}
          </span>
        </div>
        <div className="tm-set-row">
          <span>Vault identity</span>
          <span>
            {values?.[1] ?? "Checking…"} · {source(saved, view.groups, "identity", identity)}
          </span>
        </div>
      </div>
    </section>
  );
}
