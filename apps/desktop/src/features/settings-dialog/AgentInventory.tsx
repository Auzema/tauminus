// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { AgentMark, Refresh } from "@/design/icons.tsx";
import { Button } from "@/design/index.ts";
import type { AgentsClient } from "@/ipc/agents.ts";
import { activeProbes, AGENT_GROUPS, CHECK_NAME } from "@/features/hosts/add-host-environment.ts";

import type { AgentInventoryCheck } from "./use-agent-inventory.ts";

type Capability = Awaited<ReturnType<AgentsClient["capabilities"]>>[number];
type Source = Capability["status"];

const SOURCE_LABEL: Record<Source, string> = {
  hook: "hook events",
  osc7501: "OSC 7501 marks",
  screen: "the terminal screen",
  process: "process presence",
};

const agentGroups = new Set<string>(AGENT_GROUPS);

export function AgentInventory({
  check,
  agents,
  online,
}: {
  check: AgentInventoryCheck;
  agents?: (() => Promise<AgentsClient>) | undefined;
  online: boolean;
}) {
  const { inventory, error, busy, rescan } = check;
  const os = inventory?.probes.find((probe) => probe.group === "os" && probe.status === "found")
    ?.data[0]?.name;
  const family =
    os && /windows/iu.test(os)
      ? "windows"
      : os && /^(linux|darwin|freebsd|openbsd|netbsd|sunos)$/iu.test(os)
        ? "posix"
        : undefined;
  const [capabilities, setCapabilities] = useState<
    Awaited<ReturnType<AgentsClient["capabilities"]>>
  >([]);
  const [capabilityError, setCapabilityError] = useState(false);
  useEffect(() => {
    let active = true;
    void agents?.()
      .then((agentsClient) => agentsClient.capabilities(family))
      .then(
        (rows) => {
          if (active) setCapabilities(rows);
        },
        () => {
          if (active) setCapabilityError(true);
        },
      );
    return () => {
      active = false;
    };
  }, [agents, family]);
  const checks = inventory ? activeProbes(inventory) : [];
  const probes = checks.filter((p) => agentGroups.has(p.group));
  const extras = checks.find((p) => p.group === "other-clis");
  const detected = extras?.status === "found" ? extras.data : [];
  const sourceOf = (name: string) => capabilities.find((row) => row.name === name);
  // An agent with no inventory line (a custom command, or any agent before a
  // check or when the host is offline): its status source is known without
  // one, so it is listed on its own.
  const probed = new Set(probes.map((probe) => CHECK_NAME[probe.group]));
  const unprobed = capabilities.filter((row) => row.id !== "gemini-cli" && !probed.has(row.name));
  // As the reference: every agent on its own line, found or not, with where it runs
  // from and where its status comes from.
  return (
    <section aria-label="Agent CLIs" className="tm-set-block">
      <div className="tm-set-subhead">
        <h3 className="tm-set-gh">Agent CLIs</h3>
        <Button
          size="sm"
          icon={<Refresh />}
          disabled={busy || !online}
          {...(!online ? { reason: "The host is offline" } : {})}
          onClick={rescan}
        >
          Rescan
        </Button>
      </div>
      {!busy && error && (
        <p role="alert" className="tm-set-error">
          {error}
        </p>
      )}
      {!busy && !error && !probes.length && !extras && (
        <p className="tm-set-desc">Not checked yet. Rescan only reads; nothing is installed.</p>
      )}
      {capabilityError && (
        <p role="alert" className="tm-set-error">
          Could not read agent status sources.
        </p>
      )}
      {extras?.status === "failed" && !busy && (
        <p role="alert" className="tm-set-error">
          Other CLI check failed. {extras.reason}
        </p>
      )}
      {(probes.length > 0 || detected.length > 0 || unprobed.length > 0) && (
        <ul className="tm-set-agents">
          {probes.map((probe) => {
            const name = CHECK_NAME[probe.group] ?? probe.group;
            const item = probe.data[0];
            const source = sourceOf(name);
            const state =
              probe.status === "notFound"
                ? { text: "Not installed", tone: "off" }
                : probe.status === "failed"
                  ? { text: "Check failed", tone: "bad" }
                  : item
                    ? { text: "Found", tone: "ok" }
                    : { text: "Not checked", tone: "off" };
            return (
              <li key={probe.group}>
                <div>
                  <span className="tm-set-agent-name">
                    <AgentIcon agent={name} fallback={<AgentMark />} />
                    <strong>{name}</strong>
                    {item?.version ? (
                      <span className="tm-set-desc">
                        {item.version.replace(/^[A-Za-z-]+\s+/u, "")}
                      </span>
                    ) : null}
                  </span>
                  <span data-tone={state.tone} data-tip={probe.reason ?? undefined}>
                    {state.text}
                  </span>
                </div>
                {item?.path ? (
                  <code className="tm-set-trunc" data-tip={item.path}>
                    {item.path}
                  </code>
                ) : null}
                {source ? <SourceLine source={source} /> : null}
              </li>
            );
          })}
          {detected.map((item) => (
            <li key={item.path}>
              <div>
                <span className="tm-set-agent-name">
                  <AgentMark />
                  <strong>{item.name}</strong>
                </span>
                <span data-tone="ok">Found</span>
              </div>
              <code className="tm-set-trunc" data-tip={item.path}>
                {item.path}
              </code>
              <p className="tm-set-desc">Launches as a custom command</p>
            </li>
          ))}
          {unprobed.map((row) => (
            <li key={row.id}>
              <div>
                <span className="tm-set-agent-name">
                  <AgentIcon agent={row.name} fallback={<AgentMark />} />
                  <strong>{row.name}</strong>
                </span>
              </div>
              <SourceLine source={row} />
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

/** Where an agent's status comes from, known with or without a check; the
 * reason stays in the tooltip. */
function SourceLine({ source }: { source: Capability }) {
  return (
    <p className="tm-set-desc" data-tip={source.statusNote ?? undefined}>
      Status from {SOURCE_LABEL[source.status]}
    </p>
  );
}
