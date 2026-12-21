// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState, useSyncExternalStore } from "react";

import { phoneLayout } from "@/app/phone-layout.ts";
import { Button } from "@/design/Button.tsx";
import { CheckCircle, Download, Offline, Refresh, WarningCircle } from "@/design/icons.tsx";
import type { QuitImpact } from "@/features/lifecycle/quit-impact.ts";

import type { UpdatesStore } from "./updates-store.ts";

function plural(count: number, singular: string, pluralForm = `${singular}s`): string {
  return `${count} ${count === 1 ? singular : pluralForm}`;
}

interface AppUpdateSectionProps {
  store: UpdatesStore;
  /** Live impact on this computer and remote hosts, reusing the Quit impact query. */
  impact?: QuitImpact | undefined;
  /** Starts refreshing live forwards and transfers while the restart list is shown. */
  onWatchImpact?: (() => () => void) | undefined;
  /** Confirms postponement on desktop. Phones use the inline status. */
  notify?: ((text: string) => void) | undefined;
}

const EMPTY_IMPACT: QuitImpact = {
  localTabs: 0,
  activeForwards: 0,
  activeTransfers: 0,
  transfersStatus: { kind: "ready" },
  plainSshByHost: [],
  keeping: [],
  unknown: [],
};

/**
 * Application update on This computer (spec 22.3, ADR 0033).
 *
 * Splits downloading from restarting: a finished download stops in Ready to
 * restart, lists what restarting affects on this computer (reusing the Quit
 * impact query), and lets the user Restart now or postpone with Later.
 */
export function AppUpdateSection({
  store,
  impact = EMPTY_IMPACT,
  onWatchImpact,
  notify,
}: AppUpdateSectionProps) {
  const state = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const [askingRestart, setAskingRestart] = useState(false);
  const postponedNotice = useRef<HTMLParagraphElement>(null);

  const showImpact = state.phase === "ready" && askingRestart;
  useEffect(() => {
    void store.loadVersion();
  }, [store]);

  useEffect(() => {
    if (!showImpact || !onWatchImpact) return undefined;
    return onWatchImpact();
  }, [showImpact, onWatchImpact]);

  const busy = state.phase === "checking" || state.phase === "downloading";
  const installedText = state.current ? `Tauminus ${state.current}` : "Loading…";
  const latestText = state.update ? `Tauminus ${state.update.version}` : "Not checked this session";

  const showUpdateDetails =
    state.update !== undefined &&
    (state.phase === "available" ||
      state.phase === "downloading" ||
      state.phase === "ready" ||
      ((state.phase === "failed" || state.phase === "offline") && state.failed === "install"));

  const notes = state.update?.notes.trim();
  const transfersLoading = impact.transfersStatus.kind === "loading";
  const hasLocalImpact =
    impact.localTabs > 0 ||
    impact.activeForwards > 0 ||
    impact.plainSshByHost.length > 0 ||
    impact.transfersStatus.kind !== "ready" ||
    impact.activeTransfers > 0;

  return (
    <section className="tm-set-upd-section" aria-label="Application update">
      <div className="tm-set-subhead">
        <h3 className="tm-set-gh">Application</h3>
        <Button
          size="sm"
          icon={<Refresh />}
          disabled={busy}
          {...(state.phase === "checking"
            ? { reason: "Already checking for updates" }
            : state.phase === "downloading"
              ? { reason: "Download in progress" }
              : {})}
          onClick={() => void store.check(true)}
        >
          {state.phase === "checking" ? "Checking…" : "Check for updates"}
        </Button>
      </div>

      {state.phase !== "up-to-date" && (
        <dl className="tm-set-kv">
          <dt>Installed</dt>
          <dd>{installedText}</dd>
          {latestText !== installedText && (
            <>
              <dt>Latest</dt>
              <dd>{latestText}</dd>
            </>
          )}
        </dl>
      )}

      <output className="tm-set-upd">
        {state.phase === "up-to-date" && (
          <p className="tm-set-upd-line">
            <CheckCircle className="tm-upd-ok" />
            <span>{installedText} · Up to date</span>
          </p>
        )}

        {state.phase === "offline" && state.failed !== "install" && (
          <p className="tm-set-upd-line">
            <Offline className="tm-upd-muted" />
            <span>Offline: could not reach the update server.</span>
            <Button size="sm" onClick={() => void store.check(true)}>
              Retry
            </Button>
          </p>
        )}

        {state.phase === "failed" && state.failed === "check" && (
          <p className="tm-set-upd-line tm-upd-err">
            <WarningCircle className="tm-upd-err" />
            <span>{failure("Could not check for updates", state.error)}</span>
            <Button size="sm" onClick={() => void store.check(true)}>
              Retry
            </Button>
          </p>
        )}

        {showUpdateDetails && state.update && (
          <>
            <details className="tm-set-notes" open={state.phase === "available"}>
              <summary>Release notes for {state.update.version}</summary>
              <p className="tm-set-notes-body">{notes || "No release notes provided."}</p>
            </details>

            {state.phase === "available" && (
              <div className="tm-set-actions">
                <Button
                  size="sm"
                  variant="primary"
                  icon={<Download />}
                  onClick={() => void store.download()}
                >
                  Download {state.update.version}
                </Button>
              </div>
            )}

            {state.phase === "downloading" && (
              <div className="tm-set-progress">
                <progress
                  className="tm-set-progress-bar"
                  aria-label="Download progress"
                  value={state.progress}
                  max={100}
                />
                <small>Downloading {state.progress}%</small>
              </div>
            )}

            {state.phase === "offline" && state.failed === "install" && (
              <p className="tm-set-upd-line">
                <Offline className="tm-upd-muted" />
                <span>Offline: could not reach the update server.</span>
                <Button size="sm" onClick={() => void store.download()}>
                  Retry
                </Button>
              </p>
            )}

            {state.phase === "failed" && state.failed === "install" && (
              <p className="tm-set-upd-line tm-upd-err">
                <WarningCircle className="tm-upd-err" />
                <span>{failure("Could not install the update", state.error)}</span>
                <Button size="sm" onClick={() => void store.download()}>
                  Retry
                </Button>
              </p>
            )}

            {state.phase === "ready" &&
              (askingRestart ? (
                <fieldset className="tm-set-impact" aria-label="Restart impact">
                  <strong>Restarting Tauminus on This computer:</strong>
                  <ul>
                    {impact.localTabs > 0 && (
                      <li>{plural(impact.localTabs, "local terminal and agent tab")} stop</li>
                    )}
                    {impact.transfersStatus.kind === "loading" && (
                      <li>Checking active SFTP transfers…</li>
                    )}
                    {impact.transfersStatus.kind === "error" && (
                      <li>
                        Could not check active SFTP transfers: {impact.transfersStatus.message}.
                        Restarting may stop active transfers.
                      </li>
                    )}
                    {impact.transfersStatus.kind === "ready" && impact.activeTransfers > 0 && (
                      <li>
                        {plural(impact.activeTransfers, "running SFTP transfer")} stop and can be
                        resumed
                      </li>
                    )}
                    {impact.activeForwards > 0 && (
                      <li>
                        {plural(impact.activeForwards, "active port forward")} stop until restart
                      </li>
                    )}
                    {impact.plainSshByHost.map((entry) => (
                      <li key={entry.hostId}>
                        {plural(entry.count, "plain SSH session")} on {entry.hostName} end (no tmux
                        or Herdr to reattach)
                      </li>
                    ))}
                    {!hasLocalImpact && <li>Nothing is running on this computer.</li>}
                  </ul>

                  <p className="tm-set-desc">
                    Everything listed above stops on this computer; tmux and Herdr sessions on
                    remote hosts are not stopped by this restart.
                  </p>

                  {(impact.keeping.length > 0 || impact.unknown.length > 0) && (
                    <div className="tm-set-impact-remote">
                      <strong>On remote hosts:</strong>
                      <ul>
                        {impact.keeping.map((host) => (
                          <li key={host.hostId}>
                            {host.hostName}: {host.runtime} session keeps running on the host
                          </li>
                        ))}
                        {impact.unknown.map((host) => (
                          <li key={host.hostId}>
                            {host.hostName}: {host.text}
                          </li>
                        ))}
                      </ul>
                    </div>
                  )}

                  {state.error && <p className="tm-set-error">{state.error}</p>}

                  <div className="tm-set-actions">
                    <Button
                      size="sm"
                      data-autofocus
                      disabled={state.restarting}
                      onClick={() => setAskingRestart(false)}
                    >
                      Cancel
                    </Button>
                    <Button
                      size="sm"
                      variant="primary"
                      busy={state.restarting}
                      disabled={transfersLoading || state.restarting}
                      {...(transfersLoading
                        ? { reason: "Waiting for active SFTP transfers to load" }
                        : state.restarting
                          ? { reason: "Restart in progress" }
                          : {})}
                      onClick={() => void store.restart()}
                    >
                      Restart now
                    </Button>
                  </div>
                </fieldset>
              ) : (
                <div className="tm-set-ready">
                  <p className="tm-set-upd-line">
                    <CheckCircle className="tm-upd-ok" />
                    <span>Ready to restart{state.postponed ? ", postponed" : ""}.</span>
                    <Button size="sm" variant="primary" onClick={() => setAskingRestart(true)}>
                      Restart…
                    </Button>
                    <Button
                      size="sm"
                      onClick={() => {
                        const version = state.update?.version ?? "";
                        void store.postpone().then((ok) => {
                          if (!ok) return;
                          // A toast can cover the restart warning and actions on a phone.
                          if (phoneLayout()) {
                            requestAnimationFrame(() => {
                              postponedNotice.current?.scrollIntoView({ block: "center" });
                            });
                          } else {
                            notify?.(
                              `Tauminus ${version} installs on next restart. Nothing restarts now.`,
                            );
                          }
                        });
                      }}
                    >
                      Later
                    </Button>
                  </p>
                  {state.error && <p className="tm-set-error">{state.error}</p>}
                  {state.postponed && (
                    <p ref={postponedNotice} className="tm-set-desc">
                      Tauminus {state.update.version} will be used on next start. Nothing restarts
                      now.
                    </p>
                  )}
                </div>
              ))}
          </>
        )}
      </output>
    </section>
  );
}

/**
 * What failed, then the backend's reason, which is a lower-case clause
 * ("the request to the update server failed"), never a sentence of its own.
 */
function failure(what: string, reason: string | undefined): string {
  return reason ? `${what}: ${reason}.` : `${what}.`;
}
