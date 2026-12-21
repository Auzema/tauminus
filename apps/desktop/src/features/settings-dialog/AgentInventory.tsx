// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useLocalModes } from "./LocalAgentDefault.tsx";
import { useEffect, useState } from "react";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { AgentMark, Refresh } from "@/design/icons.tsx";
import { Button } from "@/design/index.ts";
import type { AgentsClient } from "@/ipc/agents.ts";

import type { AgentInventoryCheck } from "./use-agent-inventory.ts";

type Capability = Awaited<ReturnType<AgentsClient["capabilities"]>>[number];
type Source = Capability["status"];

const SOURCE_LABEL: Record<Source, string> = {
  hook: "hook events",
  osc7501: "OSC 7501 marks",
  screen: "the terminal screen",
  process: "process presence",
};

const agentNames: Record<string, string> = {
  claude: "Claude Code",
  codex: "Codex",
  opencode: "OpenCode",
  gemini: "Gemini CLI",
};

export function AgentInventory({
  local,
  label,
  check,
  agents,
  online,
}: {
  local: boolean;
  label: string;
  check: AgentInventoryCheck;
  agents?: (() => Promise<AgentsClient>) | undefined;
  online: boolean;
}) {
  const modes = useLocalModes(local ? agents : undefined, check);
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
  const probes = inventory?.probes.filter((p) => Object.hasOwn(agentNames, p.group)) ?? [];
  const sourceOf = (name: string) => capabilities.find((row) => row.name === name);
  // An agent with no inventory line (a custom command, or any agent before a
  // check or when the host is offline): its status source is known without
  // one, so it is listed on its own.
  const probed = new Set(probes.map((probe) => agentNames[probe.group]));
  const unprobed = capabilities.filter((row) => !probed.has(row.name));
  const needsConnection = !online && !probes.length;
  return (
    <>
      <section aria-label="Agent CLIs" className="tm-set-block">
        <div className="tm-set-subhead">
          <h3 className="tm-set-gh">
            Agent CLIs <span className="tm-set-desc">· {label}</span>
          </h3>
          <Button
            size="sm"
            icon={<Refresh />}
            busy={busy}
            disabled={!online}
            {...(!online ? { reason: "The host is offline" } : {})}
            onClick={rescan}
          >
            Rescan
          </Button>
        </div>
        {!busy && !needsConnection && error && (
          <p role="alert" className="tm-set-error">
            {error}
          </p>
        )}
        {!busy && needsConnection && (
          <p className="tm-set-desc">Connect to {label} to check installed agent CLIs.</p>
        )}
        {online && !busy && !error && !probes.length && (
          <p className="tm-set-desc">Not checked yet. Rescan only reads; nothing is installed.</p>
        )}
        {capabilityError && (
          <p role="alert" className="tm-set-error">
            Could not read agent status sources.
          </p>
        )}
        {!needsConnection && (probes.length > 0 || unprobed.length > 0) && (
          <ul className="tm-set-agents">
            {probes.map((probe) => {
              const name = agentNames[probe.group] ?? probe.group;
              const item = probe.data[0];
              const source = sourceOf(name);
              const state =
                probe.status === "notFound"
                  ? { text: "Not installed", tone: "off" }
                  : probe.status === "failed"
                    ? { text: "Check failed", tone: "bad" }
                    : probe.status === "unsupported"
                      ? { text: "Unavailable", tone: "off" }
                      : item
                        ? { text: "Found", tone: "ok" }
                        : { text: "Not checked", tone: "off" };
              const summary = (
                <span className="tm-set-agent-summary">
                  <span className="tm-set-agent-name">
                    <AgentIcon agent={name} fallback={<AgentMark />} />
                    <strong data-tip={source && sourceTip(source)}>{name}</strong>
                    {item?.version ? (
                      <span className="tm-set-desc">
                        {item.version.replace(/^[A-Za-z-]+\s+/u, "")}
                      </span>
                    ) : null}
                  </span>
                  <span data-tone={state.tone} data-tip={probe.reason ?? undefined}>
                    {state.text}
                  </span>
                </span>
              );
              const paths = probe.data.filter((entry) => entry.path);
              return (
                <li key={probe.group}>
                  {probe.status === "found" && paths.length ? (
                    <details>
                      <summary>{summary}</summary>
                      {paths.map((entry) => (
                        <code key={entry.path} className="wrap-anywhere">
                          {entry.path}
                        </code>
                      ))}
                      {item && (
                        <p className="tm-set-desc">
                          {item.signedIn === "signedIn"
                            ? "Signed in"
                            : item.signedIn === "signedOut"
                              ? "Signed out"
                              : "Sign-in unknown"}
                        </p>
                      )}
                      {local && probe.group === "opencode" && item && (
                        <details>
                          <summary>Configure permissions</summary>
                          <p className="tm-set-desc">
                            Review the permission schema for OpenCode{" "}
                            {item.version ?? "on this device"} before editing opencode.json or
                            opencode.jsonc in your project. Choose ask, allow or deny per action
                            where supported. Keep existing restrictions and restart OpenCode.
                            Tauminus leaves the configuration unchanged.
                          </p>
                        </details>
                      )}
                    </details>
                  ) : (
                    summary
                  )}
                </li>
              );
            })}
            {unprobed.map((row) => (
              <li key={row.id}>
                <div>
                  <span className="tm-set-agent-name">
                    <AgentIcon agent={row.name} fallback={<AgentMark />} />
                    <strong data-tip={sourceTip(row)}>{row.name}</strong>
                  </span>
                </div>
              </li>
            ))}
          </ul>
        )}
      </section>
      {local && modes && (
        <section aria-label="Launch permissions" className="tm-set-block">
          <h3 className="tm-set-gh">
            Launch permissions <span className="tm-set-desc">· This computer</span>
          </h3>
          <div className="tm-set-rows">
            {modes.header}
            {probes.map((probe) => modes.row(probe.group, agentNames[probe.group] ?? probe.group))}
            {modes.footer}
          </div>
        </section>
      )}
    </>
  );
}

function sourceTip(source: Capability) {
  const label = "Status from " + SOURCE_LABEL[source.status];
  return source.statusNote ? label + ". " + source.statusNote : label;
}
