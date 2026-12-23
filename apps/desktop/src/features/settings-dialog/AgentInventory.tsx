// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useLocalModes } from "./LocalAgentDefault.tsx";
import { useEffect, useState } from "react";
import { ProductIcon } from "@/design/BrandMark.tsx";
import { AgentMark, Refresh } from "@/design/icons.tsx";
import { Button } from "@/design/index.ts";
import type { AgentsClient } from "@/ipc/agents.ts";
import type { InventoryView } from "@/ipc/index.ts";

import type { AgentInventoryCheck } from "./use-agent-inventory.ts";

type Capability = Awaited<ReturnType<AgentsClient["capabilities"]>>[number];
type Source = Capability["status"];
type AgentsView = NonNullable<InventoryView["agents"]>;
type AgentProductView = InventoryView["products"][number];
type ProbeView = InventoryView["probes"][number];
type Install = AgentsView["installs"][number];

const SOURCE_LABEL: Record<Source, string> = {
  hook: "hook events",
  osc7501: "OSC 7501 marks",
  screen: "the terminal screen",
  process: "process presence",
};

const SOURCE_KIND: Record<string, string> = {
  npm: "npm",
  homebrewFormula: "Homebrew",
  homebrewCask: "Homebrew cask",
  pypi: "PyPI",
  winget: "WinGet",
};

const EVIDENCE: Record<string, string> = {
  entryPoint: "Identified by the file its package or installer puts in place",
  installPath: "Identified by the folder its installer uses",
  fileMetadata: "Identified by the program's version information",
  versionCommand: "Identified by its own version check",
};

const TARGET: Record<string, string> = {
  missing: "Its target is missing",
  denied: "Its target cannot be read",
  unknown: "Its target was not followed",
};

/** One row: a catalog product, or an install that only its command name ties to one. */
interface Row {
  key: string;
  name: string;
  product?: AgentProductView;
  probe?: ProbeView;
  /** Installs evidence ties to the product. */
  installs: Install[];
  /**
   * Installs only their name ties to the product, at a path the product's own
   * version check lists: the same copy, so it stays in this row.
   */
  byName: Install[];
  /** Both, in the order the inventory lists them: the first is the one a shell runs. */
  copies: Install[];
  /** For a row of unconfirmed installs: the products their name could be. */
  candidates?: string[];
}

/** The command a path runs, without the extension Windows finds it by. */
function commandOf(path: string): string {
  const file = path.split(/[\\/]/u).at(-1) ?? path;
  return file.replace(/\.(exe|com|cmd|bat|ps1)$/iu, "").toLowerCase() || path;
}

/** Whether two paths name one file: Windows paths compare without case. */
/**
 * A path as the inventory compares it (`normal` in the domain): on a drive
 * with `/` and in lower case, as Windows compares names, and on any system
 * with repeated separators collapsed, as a shell joins a `PATH` entry that
 * ends in `/` with a name (`/usr/bin//opencode`).
 */
function normalPath(path: string): string {
  const spelled = /^[A-Za-z]:[\\/]/u.test(path) ? path.replaceAll("\\", "/").toLowerCase() : path;
  return spelled.replaceAll(/\/{2,}/gu, "/");
}

function samePath(a: string, b: string): boolean {
  return normalPath(a) === normalPath(b);
}

/**
 * The rows of a host's agent CLIs, in catalog order: every product Tauminus
 * can launch, every other product with an install, then one row per command
 * name that only its name ties to a product, with every install of that name
 * (a `.cmd` and a `.ps1` beside it are two). An unconfirmed install at a path
 * a product's own version check lists is that product's row. A product is
 * listed as not found only when no install, confirmed or not, could be it.
 */
function rows(inventory: InventoryView | undefined): { listed: Row[]; absent: string[] } {
  const products = inventory?.products ?? [];
  const installs = inventory?.agents?.installs ?? [];
  const unconfirmed = installs.filter((install) => install.product === null);
  const maybe = new Set(unconfirmed.flatMap((install) => install.candidates));
  const claimed = new Set<Install>();
  const listed: Row[] = [];
  const absent: string[] = [];
  for (const product of products) {
    const mine = installs.filter((install) => install.product === product.id);
    const probe = product.probeGroup
      ? inventory?.probes.find((p) => p.group === product.probeGroup)
      : undefined;
    const checked = (probe?.data ?? []).map((entry) => entry.path).filter(Boolean);
    const byName = unconfirmed.filter(
      (install) =>
        install.candidates.includes(product.id) &&
        install.paths.some((path) => checked.some((other) => samePath(path, other))),
    );
    for (const install of byName) claimed.add(install);
    if (product.launchId !== null || mine.length > 0 || byName.length > 0) {
      listed.push({
        key: product.id,
        name: product.name,
        product,
        ...(probe ? { probe } : {}),
        installs: mine,
        byName,
        copies: installs.filter((install) => mine.includes(install) || byName.includes(install)),
      });
    } else if (!maybe.has(product.id)) absent.push(product.name);
  }
  const nameOf = (id: string) => products.find((p) => p.id === id)?.name ?? id;
  const byCommand = new Map<string, Install[]>();
  for (const install of unconfirmed.filter((i) => !claimed.has(i))) {
    const command = commandOf(install.paths[0] ?? "");
    byCommand.set(command, [...(byCommand.get(command) ?? []), install]);
  }
  for (const [command, group] of byCommand) {
    const candidates = [...new Set(group.flatMap((install) => install.candidates))];
    listed.push({
      key: "unconfirmed:" + command,
      name: command,
      installs: [],
      byName: group,
      copies: group,
      candidates: candidates.map(nameOf),
    });
  }
  return { listed, absent };
}

const at = (ms: number) => new Date(ms).toLocaleString();

/** A reason the backend writes in lower case, as a sentence of its own. */
function sentence(text: string): string {
  const first = text.charAt(0).toUpperCase() + text.slice(1);
  return /[.!?]$/u.test(first) ? first : first + ".";
}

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
        (list) => {
          if (active) setCapabilities(list);
        },
        () => {
          if (active) setCapabilityError(true);
        },
      );
    return () => {
      active = false;
    };
  }, [agents, family]);
  const { listed, absent } = rows(inventory);
  const launchable = listed.filter((row) => row.probe);
  // A launch adapter no product names (a custom command), and every adapter
  // before the host's inventory lists the catalog: its status source is
  // known without a check, so it is listed on its own.
  const adapters = new Set(listed.map((row) => row.product?.launchId).filter(Boolean));
  const unprobed = capabilities.filter((row) => !adapters.has(row.id));
  const found = inventory?.agents ?? null;
  const checked = launchable.length > 0 || Boolean(found);
  const needsConnection = !online && !checked;
  const concluded = found?.status === "found" || found?.status === "notFound";
  const unread = found && (found.status === "failed" || found.status === "unsupported");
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
        {online && !busy && !error && !checked && (
          <p className="tm-set-desc">Not checked yet. Rescan only reads; nothing is installed.</p>
        )}
        {unread && (
          <p className="tm-set-desc">
            {found.status === "failed"
              ? "Could not list the agent CLIs here"
              : "Agent CLIs are not listed on this host"}
            {found.reason ? ": " + sentence(found.reason) : "."}
            {found.installs.length > 0 && found.observedMs !== null
              ? ` Showing what was found ${at(found.observedMs)}.`
              : ""}
          </p>
        )}
        {capabilityError && (
          <p role="alert" className="tm-set-error">
            Could not read agent status sources.
          </p>
        )}
        {!needsConnection && (listed.length > 0 || unprobed.length > 0) && (
          <ul className="tm-set-agents">
            {listed
              .filter((row) => checked || !row.product?.launchId)
              .map((row) => (
                <AgentRow
                  key={row.key}
                  row={row}
                  local={local}
                  capability={capabilities.find((c) => c.id === row.product?.launchId)}
                  agentsStatus={found}
                />
              ))}
            {(checked ? unprobed : capabilities).map((row) => (
              <li key={row.id}>
                <details>
                  <summary aria-label={row.name}>
                    <span className="tm-set-agent-summary">
                      <span className="tm-set-agent-name">
                        <ProductIcon product={row.id} fallback={<AgentMark />} />
                        <strong>{row.name}</strong>
                      </span>
                    </span>
                  </summary>
                  <p className="tm-set-desc">{sourceText(row)}</p>
                </details>
              </li>
            ))}
          </ul>
        )}
        {!needsConnection && concluded && absent.length > 0 && (
          <details className="tm-set-agents-more">
            <summary>{absent.length} more not found</summary>
            <p className="tm-set-desc">{absent.join(", ")}</p>
          </details>
        )}
      </section>
      {local && modes && (
        <section aria-label="Launch permissions" className="tm-set-block">
          <h3 className="tm-set-gh">
            Launch permissions <span className="tm-set-desc">· This computer</span>
          </h3>
          <div className="tm-set-rows">
            {modes.header}
            {launchable.map((row) =>
              row.probe ? modes.row(row.probe.group, row.name, row.product?.id) : null,
            )}
            {modes.footer}
          </div>
        </section>
      )}
    </>
  );
}

function AgentRow({
  row,
  local,
  capability,
  agentsStatus,
}: {
  row: Row;
  local: boolean;
  capability: Capability | undefined;
  agentsStatus: AgentsView | null;
}) {
  const { product, probe, installs, byName, copies } = row;
  const item = probe?.data[0];
  const state = rowState(row);
  // The copy a shell runs first gives the row its version.
  const first = copies[0];
  const version =
    (first ? first.version : null) ?? item?.version?.replace(/^[A-Za-z-]+\s+/u, "") ?? null;
  // A product's status follows this host's system; the capability list is only for rows
  // without one.
  const status = product
    ? productText(product)
    : capability
      ? sourceText(capability)
      : row.candidates?.length
        ? "Matched by its name only. It could be " +
          row.candidates.join(" or ") +
          ", or another program."
        : null;
  const summary = (
    <span className="tm-set-agent-summary">
      <span className="tm-set-agent-name">
        <ProductIcon product={product?.id} fallback={<AgentMark />} />
        <strong data-tip={status ?? undefined}>{row.name}</strong>
        {version ? <span className="tm-set-desc">{version}</span> : null}
      </span>
      <span data-tone={state.tone}>{state.text}</span>
    </span>
  );
  const paths =
    installs.length + byName.length === 0 && probe?.status === "found"
      ? probe.data.filter((entry) => entry.path)
      : [];
  const platform =
    product && product.platform.state !== "available" ? product.platform.reason : null;
  const fresh = freshness(row, agentsStatus);
  return (
    <li>
      <details>
        <summary>{summary}</summary>
        {status && <p className="tm-set-desc">{status}</p>}
        {probe && probeText(probe) && <p className="tm-set-desc">{probeText(probe)}</p>}
        {copies.map((install) => (
          <InstallDetails
            key={install.paths.join("\n")}
            install={install}
            agents={agentsStatus}
            byName={product !== undefined && byName.includes(install)}
          />
        ))}
        {paths.map((entry) => (
          <code key={entry.path} className="wrap-anywhere">
            {entry.path}
          </code>
        ))}
        {platform && <p className="tm-set-desc">{sentence(platform)}</p>}
        {item && (
          <p className="tm-set-desc">
            {probe?.status === "found" ? "" : "At the last check that read it: "}
            {item.signedIn === "signedIn"
              ? "Signed in"
              : item.signedIn === "signedOut"
                ? "Signed out"
                : "Sign-in unknown"}
          </p>
        )}
        {product && product.launchId === null && (
          <p className="tm-set-desc">Detected only. Tauminus does not start or control it.</p>
        )}
        {fresh && <p className="tm-set-desc">{fresh}</p>}
        {local && probe?.group === "opencode" && item && (
          <details>
            <summary>Configure permissions</summary>
            <p className="tm-set-desc">
              Review the permission schema for OpenCode {item.version ?? "on this device"} before
              editing opencode.json or opencode.jsonc in your project. Choose ask, allow or deny per
              action where supported. Keep existing restrictions and restart OpenCode. Tauminus
              leaves the configuration unchanged.
            </p>
          </details>
        )}
      </details>
    </li>
  );
}

/** One installation: every `PATH` entry to it, the first the one a shell runs, and its facts. */
function InstallDetails({
  install,
  agents,
  byName = false,
}: {
  install: Install;
  agents: AgentsView | null;
  /** Shown in a product's row although only its name ties it to the product. */
  byName?: boolean;
}) {
  const facts = [
    install.version ? "Version " + install.version : "Version unknown",
    install.source
      ? install.source.kind === "vendor"
        ? "Vendor installer"
        : [SOURCE_KIND[install.source.kind] ?? install.source.kind, install.source.name]
            .filter(Boolean)
            .join(" ")
      : "Source unknown",
  ];
  const note = TARGET[install.state];
  const evidence = install.evidence
    ? EVIDENCE[install.evidence]
    : byName
      ? "Matched by its name only, at the path its version check runs"
      : null;
  return (
    <div className="tm-set-agent-install" data-stale={install.stale || undefined}>
      {install.paths.map((path) => (
        <code key={path} className="wrap-anywhere">
          {path}
        </code>
      ))}
      <p className="tm-set-desc">
        {facts.join(" · ")}
        {note ? " · " + note : ""}
      </p>
      {evidence && <p className="tm-set-desc">{evidence}.</p>}
      {install.stale && (
        <p className="tm-set-desc">
          Not seen by the last check
          {agents?.reason ? ", which failed: " + sentence(agents.reason) : "."}
        </p>
      )}
    </div>
  );
}

/** When the row's facts were last checked, and when they were last seen if older. */
function freshness(row: Row, agents: AgentsView | null): string | null {
  const fromInventory = row.installs.length + row.byName.length > 0 ? agents : null;
  const checked = Math.max(row.probe?.checkedMs ?? 0, fromInventory?.checkedMs ?? 0);
  if (checked === 0) return null;
  const stale =
    row.probe?.status === "failed" ||
    [...row.installs, ...row.byName].some((install) => install.stale);
  const seen = stale ? (fromInventory?.observedMs ?? row.probe?.observedMs ?? null) : null;
  return `Checked ${at(checked)}` + (seen !== null ? ` · last seen ${at(seen)}` : "");
}

/** What the product's own version check said, when there is more to say than its paths. */
function probeText(probe: ProbeView): string | null {
  const why = probe.reason ? ": " + sentence(probe.reason) : ".";
  if (probe.status === "failed") return "Version check failed" + why;
  if (probe.status === "unsupported") return "Version check not run here" + why;
  if (probe.status === "notFound") return "Its version check found nothing" + why;
  return null;
}

function rowState(row: Row): { text: string; tone: Tone } {
  const { probe, installs, byName } = row;
  // A failed version check is shown whatever the inventory holds.
  if (probe?.status === "failed") return { text: "Check failed", tone: "bad" };
  const all = [...installs, ...byName];
  if (all.length > 0) {
    if (all.every((install) => install.stale)) return { text: "Stale", tone: "warn" };
    if (row.candidates) return { text: "Unconfirmed", tone: "off" };
    if (all.every((install) => install.state === "missing")) {
      return { text: "Target missing", tone: "bad" };
    }
    if (installs.length === 0 && probe?.status !== "found") {
      return { text: "Unconfirmed", tone: "off" };
    }
    return { text: all.length > 1 ? `${all.length} installs` : "Found", tone: "ok" };
  }
  if (!probe) return { text: "Not checked", tone: "off" };
  if (probe.status === "notFound") return { text: "Not installed", tone: "off" };
  if (probe.status === "unsupported") return { text: "Unavailable", tone: "off" };
  return probe.data[0] ? { text: "Found", tone: "ok" } : { text: "Not checked", tone: "off" };
}

type Tone = "ok" | "off" | "bad" | "warn";

function sourceText(source: Capability) {
  const label = "Status from " + SOURCE_LABEL[source.status] + ".";
  return source.statusNote ? label + " " + sentence(source.statusNote) : label;
}

function productText(product: AgentProductView) {
  const sources = product.statusSources;
  const note = product.statusNote ? " " + sentence(product.statusNote) : "";
  if (!sources?.length) return "Status from " + SOURCE_LABEL.process + "." + note;
  return "Status from " + sources.map((s) => SOURCE_LABEL[s]).join(", ") + "." + note;
}
