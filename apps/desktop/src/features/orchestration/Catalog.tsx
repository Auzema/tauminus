// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useEffect, useRef, useState } from "react";
import type { InventoryView, PreflightClient } from "@/ipc/preflight.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { Button, Field, Select, Switch } from "@/design/index.ts";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { AgentMark, Refresh } from "@/design/icons.tsx";
import { CliDetails } from "./CliDetails.tsx";
import {
  catalog,
  choice,
  preferenceKey,
  readPreferences,
  rolesKey,
  type Agent,
  type Choice,
  type Host,
  type Destination,
  type Preferences,
  type Role,
} from "./plan.ts";

type Scan = { inventory?: InventoryView; error?: string; busy?: boolean };

const roles: { label: string; value: Role }[] = [
  { label: "Parent", value: "parent" },
  { label: "Worker", value: "worker" },
  { label: "Both roles", value: "both" },
];

export function useCatalog(
  preflight: PreflightClient | undefined,
  host: Host,
  storage: Storage | undefined,
) {
  const [prefs, setPrefs] = useState<Preferences>(() => readPreferences(storage));
  const [saveError, setSaveError] = useState("");
  const [scans, setScans] = useState(new Map<Host, Scan>());
  const requests = useRef(new Set<Host>());
  const scan = scans.get(host);

  // Reading stored inventory does not start a scan or contact the provider.
  useEffect(() => {
    if (!preflight || scan || requests.current.has(host)) return undefined;
    let active = true;
    void preflight.get(host).then(
      (inventory) => {
        if (active)
          setScans((previous) =>
            previous.has(host) ? previous : new Map(previous).set(host, { inventory }),
          );
      },
      (error: unknown) => {
        if (active)
          setScans((previous) =>
            previous.has(host)
              ? previous
              : new Map(previous).set(host, { error: messageOf(error) }),
          );
      },
    );
    return () => {
      active = false;
    };
  }, [host, preflight, scan]);

  async function rescan() {
    if (!preflight || requests.current.has(host)) return;
    requests.current.add(host);
    setScans((previous) => new Map(previous).set(host, { ...scan, busy: true }));
    try {
      const inventory = await preflight.run(host);
      setScans((previous) => new Map(previous).set(host, { inventory }));
    } catch (error) {
      setScans((previous) => new Map(previous).set(host, { ...scan, error: messageOf(error) }));
    } finally {
      requests.current.delete(host);
    }
  }

  function configure(item: Agent, value: Choice) {
    const next = new Map(prefs).set(preferenceKey(host, item), value);
    setPrefs(next);
    try {
      storage?.setItem(rolesKey, JSON.stringify(Object.fromEntries(next)));
      if (storage) window.dispatchEvent(new Event("tauminus-roles-changed"));
      setSaveError(storage ? "" : "Role choices last until this window closes.");
    } catch {
      setSaveError("Could not save role choices on this device.");
    }
  }
  return {
    host,
    prefs,
    scans,
    scan,
    rescan,
    configure,
    saveError,
    agents: catalog(scan?.inventory),
    canScan: !!preflight,
    storage,
  };
}
export type CatalogState = ReturnType<typeof useCatalog>;

export function HostSelect({
  hosts,
  host,
  change,
}: {
  hosts: Destination[];
  host: Host;
  change: (host: Host) => void;
}) {
  return (
    <Field label="Host">
      {(props) => (
        <Select
          {...props}
          describeValue
          value={host ?? ""}
          options={hosts.map((h) => ({
            value: h.id ?? "",
            label: h.name + (h.prod ? " (production)" : "") + (h.connected ? "" : " (offline)"),
          }))}
          placeholder="Select host"
          onChange={(v) => change(v || null)}
        />
      )}
    </Field>
  );
}

function scanStatus(agent: Agent) {
  if (agent.status === "found") return agent.path || "Installed";
  if (agent.status === "notFound") return "Not installed";
  if (agent.status === "failed") return agent.reason || "Scan failed";
  return "Not scanned";
}

export function CliSettings({
  state,
  hosts,
  change,
  children,
}: {
  children: ReactNode;
  state: CatalogState;
  hosts: Destination[];
  change: (host: Host) => void;
}) {
  const { host, scan, agents, prefs, configure } = state;
  const online = hosts.some((h) => h.id === host && h.connected);
  const reason = !state.canScan
    ? "CLI scans are unavailable in this window."
    : !online
      ? "Connect this host before scanning."
      : "";
  return (
    <section className="orchestra-page tm-scroll-page" aria-label="CLIs and accounts">
      <div className="orchestra-pair items-end">
        <HostSelect host={host} hosts={hosts} change={change} />
        <Button
          className="justify-self-start"
          variant="primary"
          onClick={() => void state.rescan()}
          icon={<Refresh />}
          busy={!!scan?.busy}
          disabled={!!reason}
          reason={reason}
        >
          Scan CLIs
        </Button>
      </div>
      <p className="orchestra-hint">
        Choose which CLIs can plan or run tasks on this host. Roles are saved on this device. Open
        Details to check the CLI’s account and models.
      </p>
      {children}
      {reason && <p className="orchestra-note">{reason}</p>}
      {scan?.error && (
        <p role="alert" className="orchestra-error">
          {scan.error}
        </p>
      )}
      {state.saveError && (
        <p role="alert" className="orchestra-error">
          {state.saveError}
        </p>
      )}
      <ul>
        {agents.map((item) => {
          const current = choice(prefs, host, item);
          const key = preferenceKey(host, item);
          return (
            <li key={key} className="border-t border-line py-3">
              <div className="orchestra-cli">
                <Switch
                  aria-label={"Enable " + item.name}
                  checked={current.enabled}
                  onChange={(enabled) => configure(item, { ...current, enabled })}
                />
                <div className="min-w-0">
                  <div className="flex items-center gap-2">
                    <AgentIcon agent={item.name} fallback={<AgentMark />} />
                    <strong>{item.name}</strong>
                    <span className="truncate text-muted">{item.version || item.command}</span>
                  </div>
                  <p
                    className="truncate font-mono text-[length:var(--tm-fs-xs)] text-muted"
                    data-tip={scanStatus(item)}
                  >
                    {scanStatus(item)}
                  </p>
                </div>
                <Select
                  aria-label={"Role for " + item.name}
                  describeValue
                  value={current.role}
                  options={roles}
                  disabled={!current.enabled}
                  reason={"Enable " + item.name + " first."}
                  onChange={(value) => {
                    const role = roles.find((option) => option.value === value)?.value;
                    if (role) configure(item, { ...current, role });
                  }}
                />
                {item.cli !== "custom" && <CliDetails state={state} agent={item} online={online} />}
              </div>
            </li>
          );
        })}
      </ul>
      <p className="orchestra-hint">
        Sign in or switch accounts in the CLI on this host. In Team, enter the name of a saved Codex
        profile or OpenCode agent.
      </p>
    </section>
  );
}
