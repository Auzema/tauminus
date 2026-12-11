// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { AgentMark, Refresh } from "@/design/icons.tsx";
import { IconButton } from "@/design/index.ts";
import type { AgentsClient } from "@/ipc/agents.ts";

import type { InventoryView, PreflightClient } from "@/ipc/index.ts";

import { Chip, Item, Pill, SectionHead, type Tone } from "./parts.tsx";

type Source = Awaited<ReturnType<AgentsClient["capabilities"]>>[number]["status"];

const SOURCE_LABEL: Record<Source, string> = {
  hook: "Hook events",
  osc7501: "OSC 7501",
  screen: "Terminal screen",
  process: "Process presence",
};

/** The better the source, the warmer the pill: events are exact, presence only says it runs. */
const SOURCE_TONE: Record<Source, Tone> = {
  hook: "ok",
  osc7501: "info",
  screen: "warn",
  process: "off",
};

const agentNames: Record<string, string> = {
  claude: "Claude Code",
  codex: "Codex",
  opencode: "OpenCode",
  gemini: "Gemini CLI",
};

export function AgentInventory({
  client,
  agents,
  host,
  online,
}: {
  client: PreflightClient;
  agents?: (() => Promise<AgentsClient>) | undefined;
  host: string | null;
  online: boolean;
}) {
  const [inventory, setInventory] = useState<InventoryView>();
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
  const [error, setError] = useState("");
  const [scan, setScan] = useState(0);
  const [busy, setBusy] = useState(true);
  useEffect(() => {
    let active = true;
    const request = scan ? client.run(host) : client.get(host);
    void request
      .then(
        (value) => {
          if (active) setInventory(value);
        },
        (reason) => {
          if (active) setError(reason instanceof Error ? reason.message : String(reason));
        },
      )
      .finally(() => {
        if (active) setBusy(false);
      });
    return () => {
      active = false;
    };
  }, [client, host, scan]);
  const probes = inventory?.probes.filter((p) => Object.hasOwn(agentNames, p.group)) ?? [];
  const missingNames = probes
    .filter((p) => p.status === "notFound")
    .map((p) => agentNames[p.group]);
  const shown = probes.filter((p) => p.status !== "notFound");
  return (
    <section aria-label="Agent CLIs">
      <SectionHead
        title="Agent CLIs"
        tip="What the last check found. Rescan checks again; it reads only, nothing is installed."
      >
        <IconButton
          size="sm"
          label="Rescan"
          icon={<Refresh />}
          disabled={busy || !online}
          {...(!online ? { reason: "The host is offline" } : {})}
          onClick={() => {
            setBusy(true);
            setError("");
            setScan((n) => n + 1);
          }}
        />
      </SectionHead>
      {error && (
        <p role="alert" className="tm-set-error">
          {error}
        </p>
      )}
      {!busy && !error && !probes.length && (
        <p className="tm-set-hint">Agent CLIs have not been checked yet.</p>
      )}
      {probes.length > 0 && (
        <ul className="tm-set-items">
          {shown.flatMap((probe) =>
            probe.data.length
              ? probe.data.map((item) => (
                  <Item
                    key={`${probe.group}${item.path}`}
                    icon={<AgentIcon agent={agentNames[probe.group]} fallback={<AgentMark />} />}
                    name={agentNames[probe.group]}
                    chips={
                      item.version ? (
                        <Chip>{item.version.replace(/^[A-Za-z-]+\s+/u, "")}</Chip>
                      ) : undefined
                    }
                    sub={item.path}
                    tip={item.path}
                    status={<Pill tone="ok">Installed</Pill>}
                  />
                ))
              : [
                  <Item
                    key={probe.group}
                    icon={<AgentIcon agent={agentNames[probe.group]} fallback={<AgentMark />} />}
                    name={agentNames[probe.group]}
                    status={
                      <Pill
                        tone={probe.status === "failed" ? "bad" : "off"}
                        tip={probe.reason ?? undefined}
                      >
                        {probe.status === "failed" ? "Check failed" : "Not checked"}
                      </Pill>
                    }
                  />,
                ],
          )}
          {missingNames.length > 0 && (
            <li className="tm-set-fold">
              {missingNames.length === 1
                ? `${missingNames[0]}: Not installed`
                : `${missingNames.length} not installed (${missingNames.join(", ")})`}
            </li>
          )}
        </ul>
      )}
      {agents && (
        <section aria-label="Status sources">
          <SectionHead
            title="Status sources"
            tip="Where each agent's state (working, needs input, done) comes from. Hover a source for the details."
          />
          {capabilityError && (
            <p role="alert" className="tm-set-error">
              Could not read agent status sources.
            </p>
          )}
          {capabilities.length > 0 && (
            <ul className="tm-set-items">
              {capabilities.map((row) => (
                <Item
                  key={row.id}
                  icon={<AgentIcon agent={row.name} fallback={<AgentMark />} />}
                  name={row.name}
                  status={
                    <Pill tone={SOURCE_TONE[row.status]} tip={row.statusNote ?? undefined}>
                      {SOURCE_LABEL[row.status]}
                    </Pill>
                  }
                />
              ))}
            </ul>
          )}
        </section>
      )}
    </section>
  );
}
