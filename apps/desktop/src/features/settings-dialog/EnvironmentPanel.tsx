// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useRef, useState } from "react";

import { Button, Select } from "@/design/index.ts";
import type {
  InstallClient,
  InstallRuntime,
  InterruptedView,
  InventoryView,
  PreflightClient,
} from "@/ipc/index.ts";

import { InstallDialog } from "./InstallDialog.tsx";

const GROUP_LABEL: Record<string, string> = {
  os: "System",
  shells: "Shells",
  access: "Account",
  claude: "Claude Code",
  codex: "Codex",
  opencode: "OpenCode",
  gemini: "Gemini CLI",
  runtimes: "tmux and Herdr",
};

const STATUS_LABEL: Record<string, string> = {
  found: "Found",
  notFound: "Not found",
  unsupported: "Unsupported",
  failed: "Check failed",
};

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
export function shellName(name: string | undefined): string {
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
  const current = inventory?.defaultShell ?? login?.path;

  return (
    <div className="tm-set-env">
      <div className="tm-set-row">
        <div className="tm-set-text">
          <span className="tm-set-label" id="tm-env-shell">
            Default shell
          </span>
          <p className="tm-set-desc">
            New terminals on {label} start this shell. Terminals already open keep theirs.
          </p>
          <p className="tm-set-meta">
            <span>{inventory?.defaultShell ? "Chosen" : "Login shell"}</span>
            <span>This device only</span>
          </p>
        </div>
        <div className="tm-set-ctl">
          {usable ? (
            <Select
              aria-labelledby="tm-env-shell"
              value={current}
              options={choices.map((s) => ({
                value: s.path,
                label: `${s.name}${s.version ? ` ${s.version.replace(new RegExp(`^${s.name}\\s*`), "")}` : ""} (${s.path})`,
              }))}
              onChange={(path) => {
                const chosen = shellName(choices.find((s) => s.path === path)?.name);
                void take(client.setDefaultShell(host, path), "Not saved.", () =>
                  notify?.(`New terminals on ${label} use ${chosen}. Existing tabs are unchanged.`),
                );
              }}
            />
          ) : (
            <span className="tm-set-desc">
              {choices.length > 0
                ? "The last check failed. Check again to change the default."
                : "No shell found yet. Check the environment first."}
            </span>
          )}
        </div>
      </div>
      <div className="tm-set-note">
        <Button size="sm" busy={checking} disabled={checking} onClick={check}>
          Check environment
        </Button>
        {inventory && inventory.probes.length === 0 ? <p>Not checked yet.</p> : null}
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
      {inventory && inventory.probes.length > 0 ? (
        <ul className="tm-set-facts" aria-label={`Environment of ${label}`}>
          {inventory.probes.map((p) => (
            <li key={p.group}>
              <strong>{GROUP_LABEL[p.group] ?? p.group}</strong>
              <span data-status={p.status}>{STATUS_LABEL[p.status] ?? p.status}</span>
              {p.reason ? <span className="tm-set-desc">{p.reason}</span> : null}
              {p.observedMs !== null ? (
                <span className="tm-set-desc">
                  Last seen {new Date(p.observedMs).toLocaleString()}
                </span>
              ) : null}
              {installs && p.group === "runtimes" && read(p) ? (
                <span className="tm-set-actions">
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
                </span>
              ) : null}
              {p.data.length > 0 ? (
                <ul>
                  {p.data.map((d) => (
                    <li key={`${d.name}${d.path}`}>
                      {d.name}
                      {d.version ? `, ${d.version}` : ""}
                      {["claude", "codex", "opencode", "gemini"].includes(p.group)
                        ? `, installed, ${SIGNED_IN[d.signedIn] ?? d.signedIn}`
                        : ""}
                      {d.observedMs !== null && p.observedMs !== null && d.observedMs < p.observedMs
                        ? `, last seen ${new Date(d.observedMs).toLocaleString()}`
                        : ""}
                    </li>
                  ))}
                </ul>
              ) : null}
            </li>
          ))}
        </ul>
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
      {inventory && !inventory.tmuxControl.enabled ? (
        <p className="tm-set-desc">
          {inventory.tmuxControl.needsUpdate ? "tmux needs an update" : "tmux tabs are off"}
          {inventory.tmuxControl.reason ? `: ${inventory.tmuxControl.reason}` : ""}
        </p>
      ) : null}
    </div>
  );
}
