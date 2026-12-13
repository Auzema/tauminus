// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useEffect, useRef, useState } from "react";
import type { InventoryView, PreflightClient } from "@/ipc/preflight.ts";
import { inspectCli, checkCliModel, type CliInfo, type ModelCheck } from "@/ipc/cli-catalog.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { Button, Field, Select, Switch, TextInput } from "@/design/index.ts";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { AgentMark, Refresh, UserMark } from "@/design/icons.tsx";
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
} from "./plan.ts";

type Scan = { inventory?: InventoryView; error?: string; busy?: boolean };

export function useCatalog(
  preflight: PreflightClient | undefined,
  host: Host,
  storage: Storage | undefined,
) {
  const [prefs, setPrefs] = useState(() => readPreferences(storage));
  const [saveError, setSaveError] = useState("");
  const [scans, setScans] = useState(new Map<Host, Scan>());
  const [details, setDetails] = useState(new Map<string, CliInfo>());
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
      setDetails((previous) => {
        const next = new Map(previous);
        for (const item of catalog(scan?.inventory)) next.delete(preferenceKey(host, item));
        return next;
      });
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
    info: (agent: Agent) => details.get(preferenceKey(host, agent)),
    remember: (agent: Agent, info: CliInfo) =>
      setDetails((previous) => new Map(previous).set(preferenceKey(host, agent), info)),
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
  const [opened, setOpened] = useState<string>();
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
        Choose which CLIs can plan or run tasks on this host. Roles are saved on this device. Scans
        and account checks run only when you ask.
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
          const available = item.status === "found";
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
                  options={[
                    { label: "Parent", value: "parent" },
                    { label: "Worker", value: "worker" },
                    { label: "Both roles", value: "both" },
                  ]}
                  disabled={!current.enabled}
                  reason={"Enable " + item.name + " first."}
                  onChange={(role) => {
                    if (role === "parent" || role === "worker" || role === "both")
                      configure(item, { ...current, role });
                  }}
                />
                {item.cli !== "custom" && (
                  <Button
                    size="sm"
                    aria-label={"Account for " + item.name}
                    icon={<UserMark />}
                    aria-expanded={opened === key}
                    disabled={!online || !available}
                    reason={online ? "Scan to find this CLI first." : "Connect the host first."}
                    onClick={() => setOpened(opened === key ? undefined : key)}
                  >
                    Account
                  </Button>
                )}
              </div>
              {opened === key && online && available && (
                <Account key={key} state={state} agent={item} />
              )}
            </li>
          );
        })}
      </ul>
      <p className="orchestra-hint">
        Use the CLI on this host to sign in or switch accounts. Keep credentials in the CLI. Saved
        Codex profiles and OpenCode agents can be selected by name in Team.
      </p>
    </section>
  );
}

export function Account({
  state,
  agent,
  model,
  onModel,
}: {
  state: CatalogState;
  agent: Agent;
  model?: string;
  onModel?: (model: string) => void;
}) {
  const [manual, setManual] = useState("");
  const selected = model ?? manual;
  const update = onModel ?? setManual;
  const [check, setCheck] = useState<{ model: string; result: ModelCheck }>();
  const [busy, setBusy] = useState<"inspect" | "catalog" | "inference">();
  const [error, setError] = useState("");
  const info = state.info(agent);
  const pending = useRef(false);

  async function request(kind: NonNullable<typeof busy>) {
    if (pending.current) return;
    pending.current = true;
    setError("");
    setCheck(undefined);
    setBusy(kind);
    try {
      if (kind === "inspect") {
        state.remember(agent, await inspectCli(state.host, agent.command));
      } else {
        const result = await checkCliModel(
          state.host,
          agent.command,
          selected.trim(),
          kind === "inference",
        );
        setCheck({ model: selected, result });
      }
    } catch (e) {
      setError(messageOf(e));
    } finally {
      setBusy(undefined);
      pending.current = false;
    }
  }

  return (
    <div className="orchestra-account">
      <div className="flex flex-wrap items-center gap-2">
        <Button
          size="sm"
          busy={busy === "inspect"}
          disabled={!!busy || !!state.scan?.busy}
          onClick={() => void request("inspect")}
          icon={<UserMark />}
        >
          {info ? "Refresh account" : "Inspect account & models"}
        </Button>
        {info && (
          <strong>
            {info.signedIn === "signedIn"
              ? "Signed in"
              : info.signedIn === "signedOut"
                ? "Signed out"
                : "Sign-in unknown"}
          </strong>
        )}
      </div>
      {info && (
        <>
          <dl className="flex flex-wrap gap-x-6 gap-y-1">
            {(
              [
                ["Account", info.account],
                ["Plan", info.plan],
                ["Usage", info.usage],
                ["Balance", info.balance],
              ] as const
            ).map(([name, value]) => (
              <div key={name}>
                <dt className="text-muted">{name}</dt>
                <dd>{value || "Not reported"}</dd>
              </div>
            ))}
          </dl>
          <p className="orchestra-hint">{info.note}</p>
          {!onModel && (
            <Field label="Model to check">
              {(props) => (
                <TextInput
                  {...props}
                  value={selected}
                  onChange={(e) => update(e.currentTarget.value)}
                  placeholder={agent.cli === "opencode" ? "provider/model" : "Model ID"}
                />
              )}
            </Field>
          )}
          {info.models.length > 0 && (
            <Field label="Reported models">
              {(props) => (
                <Select
                  {...props}
                  options={info.models.map((m) => ({ value: m, label: m }))}
                  value={selected}
                  onChange={update}
                  placeholder={"Choose from " + info.models.length + " models"}
                />
              )}
            </Field>
          )}
          <div className="flex flex-wrap items-center gap-2">
            <Button
              size="sm"
              disabled={!selected.trim() || !!busy}
              reason="Enter a model first."
              busy={busy === "catalog"}
              onClick={() => void request("catalog")}
            >
              Check catalog
            </Button>
            {info.canCheck && (
              <Button
                size="sm"
                busy={busy === "inference"}
                disabled={!selected.trim() || !!busy}
                reason="Enter a model first."
                onClick={() => void request("inference")}
              >
                Send one test request
              </Button>
            )}
          </div>
          {info.canCheck && (
            <p className="orchestra-hint">
              Only a test request sends a small prompt to the provider. It may cost money.
            </p>
          )}
          {check?.model === selected && (
            <p aria-live="polite">
              <strong className="capitalize">{check.result.status}</strong> {check.result.note}
            </p>
          )}
        </>
      )}
      {error && (
        <p className="orchestra-error" role="alert">
          {error}
        </p>
      )}
    </div>
  );
}
