// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useCallback, useEffect, useId, useRef, useState } from "react";
import {
  activeProbes,
  AGENT_GROUPS,
  CHECK_NAME as GROUP_LABEL,
} from "@/features/hosts/add-host-environment.ts";
import { familyOfText } from "@/features/hosts/project-dialog.ts";

import { AgentIcon, BrandMark, ShellIcon } from "@/design/BrandMark.tsx";
import { osMark } from "@/design/brand.ts";
import {
  AgentMark,
  Info,
  Layers,
  Refresh,
  Server,
  TerminalMark,
  UserMark,
} from "@/design/icons.tsx";
import { Button, Select } from "@/design/index.ts";
import type {
  InstallClient,
  InstallRuntime,
  InterruptedView,
  InventoryView,
  PreflightClient,
} from "@/ipc/index.ts";

import { InstallDialog } from "./InstallDialog.tsx";
import { Chip, Item, Pill, SectionHead, type Tone } from "./parts.tsx";

const STATUS_LABEL: Record<string, string> = {
  found: "Found",
  notFound: "Not found",
  unsupported: "Unsupported",
  failed: "Check failed",
};

const STATUS_TONE: Record<string, Tone> = {
  found: "ok",
  notFound: "off",
  unsupported: "off",
  failed: "bad",
};

const agents = new Set<string>(AGENT_GROUPS);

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
  if (probe.group === "access") return <UserMark />;
  if (probe.group === "runtimes") return <Layers />;
  return <AgentIcon agent={GROUP_LABEL[probe.group]} fallback={<AgentMark />} />;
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
      {agents.has(probe.group) ? (
        <Pill tone={item.signedIn === "signedIn" ? "ok" : "off"}>
          {SIGNED_IN[item.signedIn] ?? item.signedIn}
        </Pill>
      ) : null}
    </EnvironmentHelp>
  );
}

const SIGNED_IN: Record<string, string> = {
  signedIn: "Signed in",
  signedOut: "Signed out",
  unknown: "Sign-in unknown",
};

/** A check that read the runtimes. A failed check says nothing either way. */
const read = (probe: InventoryView["probes"][number]): boolean =>
  probe.status === "notFound" || probe.status === "found";

/** tmux is offered when a check found none. */
const offersTmux = (probe: InventoryView["probes"][number]): boolean =>
  read(probe) && !probe.data.some((d) => d.name === "tmux");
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
  installs,
  host,
  label,
  notify,
}: {
  client: PreflightClient;
  /** Installs a runtime on the host, on the user's click. Absent, no install is offered. */
  installs?: InstallClient | undefined;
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
  const [installing, setInstalling] = useState<InstallRuntime>();
  // An install that was interrupted, as the backend remembers it, also across a restart.
  const [interrupted, setInterrupted] = useState<{
    host: string | null;
    since: number | null;
    elsewhere: InterruptedView[];
  }>();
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

  // The warning comes from the backend's pending-check state, not from a result being shown: it
  // stays while the host is unknown and goes when a check has read it.
  const reads = useRef(0);
  const readInterrupted = useCallback(() => {
    if (!installs) return;
    // Only the newest read applies, whichever host it was for and whenever it answers: a slow
    // read of another host, or one that began before a check, must not bring a warning back.
    const mine = ++reads.current;
    installs.status(host).then(
      (status) => {
        if (mine !== reads.current) return;
        // An interruption on another endpoint is named with that endpoint and does not make this
        // host's own result unknown.
        const elsewhere = status.interrupted.filter((i) => !i.current);
        setInterrupted(
          status.unknownSinceMs !== null || elsewhere.length > 0
            ? { host, since: status.unknownSinceMs, elsewhere }
            : undefined,
        );
      },
      () => undefined,
    );
  }, [installs, host]);

  useEffect(() => {
    readInterrupted();
  }, [readInterrupted]);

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

  const check = () => {
    setChecking(true);
    // A check that stores an inventory may have ended an unknown state: ask again.
    void take(client.run(host), "Check failed.", readInterrupted).finally(() => setChecking(false));
  };

  const shells = inventory?.probes.find((p) => p.group === "shells");
  const choices =
    shells && (shells.status === "found" || shells.status === "failed") ? shells.data : [];
  const usable = shells?.status === "found";
  const login = choices.find((s) => s.login);
  const probes = inventory ? activeProbes(inventory) : [];
  const windows =
    probes.some((p) => p.group === "os" && p.data.some((d) => /^windows/iu.test(d.name))) ||
    (inventory?.defaultShell && familyOfText(inventory.defaultShell) === "windows") ||
    choices.some((shell) => familyOfText(shell.path) === "windows");
  const localWindows = host === null && windows;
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

  // Agents a check read and did not find fold into one quiet line, as the launcher does.
  const absent = probes.filter((p) => agents.has(p.group) && p.status === "notFound");
  const listed = probes.filter((p) => !absent.includes(p));
  const seen = probes.flatMap((p) => (p.observedMs === null ? [] : [p.observedMs]));
  const checkedAt = seen.length ? Math.max(...seen) : undefined;

  return (
    <div className="tm-set-env">
      <div className="tm-set-row">
        <div className="tm-set-text">
          <span className="tm-set-label" id="tm-env-shell">
            Default shell
          </span>
          <p className="tm-set-desc">Shell for new terminals on {label}.</p>
          <p className="tm-set-meta">
            {inventory?.defaultShell ? (
              <span>Chosen</span>
            ) : (
              login && !localWindows && <span>Login shell</span>
            )}
            <span>This device only</span>
            {usable && current ? (
              <EnvironmentHelp className="tm-env-path" text={current}>
                <code>{current}</code>
              </EnvironmentHelp>
            ) : null}
            {inventory && inventory.probes.length === 0 ? <span>Not checked yet.</span> : null}
            {inventory && !inventory.tmuxControl.enabled ? (
              <EnvironmentHelp text={inventory.tmuxControl.reason}>
                {inventory.tmuxControl.needsUpdate ? "tmux needs an update" : "tmux tabs are off"}
              </EnvironmentHelp>
            ) : null}
          </p>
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
            disabled={checking}
            onClick={check}
          >
            Check environment
          </Button>
          {!usable ? (
            <EnvironmentHelp
              className="tm-set-info"
              label="About checking the environment"
              text={
                choices.length > 0
                  ? "The last check failed. Check again to change the default."
                  : "No shell found yet. Check the environment first."
              }
            />
          ) : null}
        </div>
      </div>
      {error ? (
        <p className="tm-set-error" role="alert">
          {error}
        </p>
      ) : null}
      {interrupted?.host === host
        ? interrupted.elsewhere.map((other) => (
            <output key={`${other.endpoint}-${other.sinceMs}`} className="tm-set-desc">
              An interrupted install on {other.endpoint}
              {other.sinceMs !== null
                ? ` (it started at ${new Date(other.sinceMs).toLocaleTimeString()})`
                : ""}{" "}
              still waits for a check of that endpoint. The check shown for {label} is not affected.
            </output>
          ))
        : null}
      {interrupted?.host === host && interrupted.since !== null ? (
        <p className="tm-set-error" role="alert">
          An install on {label} was interrupted
          {` (it started at ${new Date(interrupted.since).toLocaleTimeString()})`}. What is
          installed there is unknown until the installer is confirmed gone and the environment is
          checked.
        </p>
      ) : null}
      {inventory && probes.length > 0 ? (
        <>
          <SectionHead
            title={
              <>
                Environment{" "}
                <EnvironmentHelp
                  className="tm-set-info"
                  label="About this environment"
                  text={`What the last check found on ${label}.`}
                />
              </>
            }
          >
            {checkedAt !== undefined ? (
              <EnvironmentHelp text={at(checkedAt)}>
                Checked{" "}
                {new Date(checkedAt).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" })}
              </EnvironmentHelp>
            ) : null}
          </SectionHead>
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
                    <Pill tone={STATUS_TONE[p.status] ?? "off"}>
                      {STATUS_LABEL[p.status] ?? p.status}
                    </Pill>
                  </EnvironmentHelp>
                }
                actions={
                  installs && !windows && p.group === "runtimes" && read(p) ? (
                    <>
                      {offersTmux(p) ? (
                        <Button size="sm" onClick={() => setInstalling("tmux")}>
                          Install tmux
                        </Button>
                      ) : null}
                      {/* Herdr Core has no source to install from. Its entry stays, with the manual
                          way, whatever else the host has. */}
                      <Button size="sm" onClick={() => setInstalling("herdr-core")}>
                        Install Herdr Core
                      </Button>
                    </>
                  ) : undefined
                }
              />
            ))}
            {absent.length > 0 ? (
              <li className="tm-set-fold">
                <EnvironmentHelp
                  text={absent.map((p) => GROUP_LABEL[p.group] ?? p.group).join(", ")}
                >
                  {absent.length === 1
                    ? `${GROUP_LABEL[absent[0]!.group] ?? absent[0]!.group} not installed`
                    : `${absent.length} agents not installed`}
                </EnvironmentHelp>
              </li>
            ) : null}
          </ul>
          {windows && installs && probes.some((p) => p.group === "runtimes" && read(p)) ? (
            <p className="tm-set-desc">
              Windows uses plain terminals. For sessions that survive a disconnect, choose a saved
              SSH host with tmux.
            </p>
          ) : null}
        </>
      ) : null}
      {installs && installing ? (
        <InstallDialog
          key={`${host ?? "local"}:${installing}`}
          client={installs}
          host={host}
          label={label}
          runtime={installing}
          onClose={() => setInstalling(undefined)}
          onEnded={() => {
            void take(client.get(host), "Could not read the saved check.");
            readInterrupted();
          }}
        />
      ) : null}
    </div>
  );
}
