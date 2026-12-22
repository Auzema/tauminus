// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useEffect, useId, useRef, useState } from "react";
import { familyOfText } from "@/features/hosts/project-dialog.ts";

import { BrandMark, ShellIcon } from "@/design/BrandMark.tsx";
import { osMark } from "@/design/brand.ts";
import { Info, Refresh, Server, TerminalMark, UserMark } from "@/design/icons.tsx";
import { Button, Select } from "@/design/index.ts";
import type { InventoryView, PreflightClient } from "@/ipc/index.ts";

import { Pill, type PillTone } from "@/design/Pill.tsx";
import { Chip, Item, SectionHead } from "./parts.tsx";

const GROUP_LABEL: Record<string, string> = {
  os: "System",
  shells: "Shells",
  access: "Account",
};

const STATUS_LABEL: Record<string, string> = {
  found: "Found",
  notFound: "Not found",
  unsupported: "Unsupported",
  failed: "Check failed",
};

const STATUS_TONE: Record<string, PillTone> = {
  found: "ok",
  notFound: "neutral",
  unsupported: "neutral",
  failed: "err",
};

const AGENT_GROUPS = new Set(["claude", "codex", "opencode", "gemini"]);

type Probe = InventoryView["probes"][number];
type Found = Probe["data"][number];

/** "5.2.21(1)-release" → "5.2", without the program's own name in front. */
function shortVersion(name: string, version: string | null | undefined): string | undefined {
  if (!version) return undefined;
  const bare = version.replace(
    new RegExp(`^${name.replace(/[.*+?^${}()|[\]\\]/gu, "\\$&")}\\s*`, "iu"),
    "",
  );
  return /\d+(?:\.\d+)?/u.exec(bare)?.[0] ?? bare;
}

/** A shell as a person names it: `powershell.exe` → PowerShell, `cmd.exe` → cmd. */
function shellLabel(name: string): string {
  const program = name.replace(/\.exe$/iu, "");
  if (/^powershell$/iu.test(program)) return "Windows PowerShell";
  if (/^pwsh$/iu.test(program)) return "PowerShell";
  return program;
}

const at = (ms: number) => new Date(ms).toLocaleString();

/** The icon of one line of the check. */
function probeIcon(probe: Probe) {
  if (probe.group === "os") {
    const mark = osMark(probe.data[0]?.name);
    return mark ? <BrandMark mark={mark} /> : <Server />;
  }
  if (probe.group === "shells") return <TerminalMark />;
  return <UserMark />;
}

function EnvironmentHelp({
  text,
  children,
  label,
  className,
}: {
  text: string | null | undefined;
  children?: ReactNode;
  label?: string;
  className?: string;
}) {
  const description = useId();
  if (!text) return <span className={className}>{children}</span>;
  return (
    <>
      <button
        type="button"
        className={className}
        aria-label={label}
        aria-describedby={description}
        data-tip={text}
        data-tip-toggle=""
      >
        {children ?? <Info aria-hidden="true" />}
      </button>
      <span id={description} hidden>
        {text}
      </span>
    </>
  );
}

/** What one line found, as chips: a shell's icon, a version, a sign-in state. */
function FoundChips({ probe, item }: { probe: Probe; item: Found }) {
  const version = shortVersion(item.name, item.version);
  const older =
    item.observedMs !== null && probe.observedMs !== null && item.observedMs < probe.observedMs;
  const tip = [item.path, item.version, older ? `last seen ${at(item.observedMs!)}` : ""]
    .filter(Boolean)
    .join(" · ");
  return (
    <EnvironmentHelp className="tm-set-found" text={tip}>
      {probe.group === "shells" ? <ShellIcon name={item.path || item.name} size={12} /> : null}
      <span>{probe.group === "shells" ? shellLabel(item.name) : item.name}</span>
      {version ? <Chip>{version}</Chip> : null}
    </EnvironmentHelp>
  );
}

/**
 * The shell's name for a toast. A host reports it, so only a plain name is
 * shown: anything else (control characters, bidi marks, a long string) reads
 * as "the chosen shell".
 */
function shellName(name: string | undefined): string {
  return name !== undefined && /^[A-Za-z0-9._+-]{1,32}$/u.test(name) ? name : "the chosen shell";
}

const message = (error: unknown): string =>
  error instanceof Error ? error.message : String(error);

/**
 * What the last environment check found on one host, and the default shell for its next
 * terminals. Reads the stored inventory; only the Check button runs probes. Open
 * terminals keep the shell they started with.
 */
export function EnvironmentPanel({
  client,
  host,
  label,
  notify,
  online,
  secondary,
}: {
  secondary?: ReactNode;
  online: boolean;
  client: PreflightClient;
  /** A saved host id, or `null` for This computer. */
  host: string | null;
  label: string;
  /** Tells the person what a saved choice did, as a toast. */
  notify?: ((text: string) => void) | undefined;
}) {
  // The answer for the host on screen; one for another host is ignored.
  const [loaded, setLoaded] = useState<{
    host: string | null;
    inventory?: InventoryView;
    error?: string;
  }>();
  const [checking, setChecking] = useState(false);
  const newest = useRef<object>(undefined);
  const inventory = loaded?.host === host ? loaded.inventory : undefined;
  const error = loaded?.host === host ? loaded.error : undefined;

  useEffect(() => {
    const mine = {};
    newest.current = mine;
    client.get(host).then(
      (view) => {
        if (newest.current === mine) setLoaded({ host, inventory: view });
      },
      (e: unknown) => {
        if (newest.current === mine) {
          setLoaded({ host, error: `Could not read the saved check. ${message(e)}` });
        }
      },
    );
    return () => {
      newest.current = undefined;
    };
  }, [client, host]);

  const take = (job: Promise<InventoryView>, failure: string, saved?: () => void) => {
    const mine = newest.current;
    return job.then(
      (view) => {
        // The choice is saved whichever host is on screen now, so it is told either way.
        saved?.();
        if (newest.current === mine) setLoaded({ host, inventory: view });
      },
      (e: unknown) => {
        if (newest.current === mine) {
          setLoaded((now) => ({
            ...(now?.host === host ? now : {}),
            host,
            error: `${failure} ${message(e)}`,
          }));
        }
      },
    );
  };

  const [expanded, setExpanded] = useState(false);
  const check = () => {
    setExpanded(true);
    setChecking(true);
    void take(client.run(host), "Check failed.").finally(() => setChecking(false));
  };

  const shells = inventory?.probes.find((p) => p.group === "shells");
  const choices =
    shells && (shells.status === "found" || shells.status === "failed") ? shells.data : [];
  const usable = shells?.status === "found";
  const login = choices.find((s) => s.login);
  const localWindows =
    host === null &&
    ((inventory?.defaultShell && familyOfText(inventory.defaultShell) === "windows") ||
      choices.some((shell) => familyOfText(shell.path) === "windows"));
  const current = inventory?.defaultShell ?? (localWindows ? "" : login?.path);
  const shellOptions = choices.map((shell) => {
    const short =
      `${shellLabel(shell.name)} ${shortVersion(shell.name, shell.version) ?? ""}`.trim();
    // Two shells of one name (Git Bash and WSL bash) are told apart by their path.
    const twin = choices.some((other) => other !== shell && other.name === shell.name);
    return {
      value: shell.path,
      label: twin ? `${short} (${shell.path})` : short,
      disabled: !usable,
    };
  });
  if (localWindows) shellOptions.unshift({ value: "", label: "System default", disabled: false });

  const probes = inventory?.probes ?? [];
  const listed = probes.filter((p) => !AGENT_GROUPS.has(p.group));
  const connect = "Connect to " + label + " to check the environment.";
  const seen = listed.flatMap((p) => (p.observedMs === null ? [] : [p.observedMs]));
  const checkedAt = seen.length ? Math.max(...seen) : undefined;

  return (
    <div className="tm-set-env">
      <div className="tm-set-row">
        <div className="tm-set-text">
          <span className="tm-set-label" id="tm-env-shell">
            Default shell
          </span>
          <p className="tm-set-desc">
            {usable
              ? "Used for new terminals."
              : !online
                ? connect
                : shells?.status === "failed"
                  ? "The last check failed. Check again to change the default."
                  : "Check which shells are available."}
          </p>
          {usable && (
            <p className="tm-set-meta">
              {inventory?.defaultShell ? (
                <span>Chosen</span>
              ) : (
                login && !localWindows && <span>Login shell</span>
              )}
              {current && (
                <EnvironmentHelp className="tm-env-path" text={current}>
                  <code>{current}</code>
                </EnvironmentHelp>
              )}
            </p>
          )}
        </div>
        <div className="tm-set-ctl">
          {usable || (localWindows && inventory?.defaultShell) ? (
            <Select
              aria-labelledby="tm-env-shell"
              value={current}
              options={shellOptions}
              onChange={(path) => {
                const name = path
                  ? shellName(choices.find((s) => s.path === path)?.name)
                  : "the system default";
                void take(client.setDefaultShell(host, path || null), "Not saved.", () =>
                  notify?.(`New terminals on ${label} use ${name}. Existing tabs are unchanged.`),
                );
              }}
            />
          ) : null}
          <Button
            size="sm"
            variant={inventory && inventory.probes.length > 0 ? "secondary" : "primary"}
            icon={<Refresh />}
            busy={checking}
            disabled={checking || !online}
            {...(!online ? { reason: connect } : {})}
            onClick={check}
          >
            Check environment
          </Button>
        </div>
      </div>
      {error ? (
        <p className="tm-set-error" role="alert">
          {error}
        </p>
      ) : null}
      {secondary}
      <details
        className="tm-set-fold"
        open={expanded}
        onToggle={(event) => setExpanded(event.currentTarget.open)}
      >
        <summary>Environment</summary>
        {listed.length > 0 && (
          <SectionHead
            title={
              <>
                {label}{" "}
                <EnvironmentHelp
                  className="tm-set-info"
                  label="About this environment"
                  text={`What the last check found on ${label}.`}
                />
              </>
            }
          >
            {checkedAt !== undefined && (
              <time dateTime={new Date(checkedAt).toISOString()} title={at(checkedAt)}>
                Checked{" "}
                {new Date(checkedAt).toLocaleTimeString([], {
                  hour: "numeric",
                  minute: "2-digit",
                })}
              </time>
            )}
          </SectionHead>
        )}
        {listed.length > 0 ? (
          <ul className="tm-set-items" aria-label={`Environment of ${label}`}>
            {listed.map((p) => (
              <Item
                key={p.group}
                icon={probeIcon(p)}
                name={GROUP_LABEL[p.group] ?? p.group}
                chips={p.data.map((d) => (
                  <FoundChips key={`${d.name}${d.path}`} probe={p} item={d} />
                ))}
                sub={
                  p.reason && (
                    <EnvironmentHelp className="tm-env-reason" text={p.reason}>
                      {p.reason}
                    </EnvironmentHelp>
                  )
                }
                status={
                  <EnvironmentHelp
                    label={`${GROUP_LABEL[p.group] ?? p.group}: ${STATUS_LABEL[p.status] ?? p.status}`}
                    text={p.observedMs !== null ? `Last seen ${at(p.observedMs)}` : undefined}
                  >
                    <Pill tone={STATUS_TONE[p.status] ?? "neutral"}>
                      {STATUS_LABEL[p.status] ?? p.status}
                    </Pill>
                  </EnvironmentHelp>
                }
              />
            ))}
          </ul>
        ) : online ? (
          <p className="tm-set-desc">
            Choose Check environment above to see the shells available on {label}.
          </p>
        ) : null}
      </details>
    </div>
  );
}
