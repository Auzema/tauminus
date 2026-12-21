// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useId, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { Button, Dialog, Select } from "@/design/index.ts";
import { SessionLogsPanel } from "@/features/recording/SessionLogsPanel.tsx";
import { Unlock } from "@/features/vault/KeysPage.tsx";
import { Download } from "@/design/icons.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { sizeText } from "@/features/command-output/records.ts";
import type { CommandOutputsClient, OutputUsageSpec } from "@/ipc/index.ts";

type Scope = "tab" | "host" | "all";
const labels = {
  tab: "Current tab",
  host: "Local shell",
  all: "Everything on this computer",
} as const;

export function HistoryStorage({
  shell,
  hostId,
}: {
  shell: Workbench;
  hostId?: string | undefined;
}) {
  const history = shell.terminalTools.history;
  const recordings = shell.recordings;
  const [origin] = useState(() => {
    const tab = hostId === undefined ? shell.workspace.activeTab : undefined;
    const host = hostId ?? null;
    const sessions = tab ? shell.terminalTools.historySessionsForTab(tab) : Promise.resolve([]);
    return {
      host,
      tab: tab?.name || (tab ? shell.tabNames.getSnapshot().get(tab.id) : undefined),
      sessions,
    };
  });
  const { view } = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const host = origin.host === null ? undefined : view.hosts.find((h) => h.id === origin.host);
  const label = host?.label ?? labels.host;
  const [exporting, setExporting] = useState(false);
  const [scope, setScope] = useState<Scope>(hostId === undefined ? "tab" : "host");
  const [location, setLocation] = useState("");
  const [sessionIds, setSessionIds] = useState<readonly string[]>([]);
  const [confirmation, setConfirmation] = useState<Scope>();
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const locationId = useId();
  useEffect(() => {
    let current = true;
    if (origin.host !== null) return undefined;
    void history?.storage().then(
      (path) => {
        if (current) setLocation(path);
      },
      (reason: unknown) => {
        if (current) setMessage(messageOf(reason));
      },
    );
    void origin.sessions.then(
      (ids) => {
        if (current) setSessionIds(ids);
      },
      (reason: unknown) => {
        if (current) setMessage(messageOf(reason));
      },
    );
    return () => {
      current = false;
    };
  }, [history, origin]);

  const target =
    scope === "tab"
      ? `This tab (${origin.tab ?? "terminal"})`
      : scope === "host"
        ? label
        : labels.all;
  const missing = () =>
    origin.host !== null && !shell.hosts.getSnapshot().view.hosts.some((h) => h.id === origin.host);
  const prepare = () => {
    if (!history || (scope === "tab" && !sessionIds.length)) return;
    setMessage("");
    setConfirmation(scope);
  };
  const remove = async () => {
    if (!confirmation || !history || busy) return;
    if (missing()) {
      setMessage("This host is no longer saved.");
      setConfirmation(undefined);
      return;
    }
    setBusy(true);
    let commands = 0;
    let logs = 0;
    let active = 0;
    let unclassified = 0;
    try {
      if (confirmation === "tab") {
        for (const session of sessionIds) {
          // oxlint-disable-next-line no-await-in-loop -- stop on the first failed deletion and report completed scopes.
          commands += await history.clearSession(session);
        }
      } else {
        commands = await history.clear(confirmation === "host" ? (origin.host ?? "") : null);
      }
      if (recordings) {
        const recordingScope =
          confirmation === "tab"
            ? { kind: "sessions" as const, sessions: [...sessionIds] }
            : confirmation === "host"
              ? ({ kind: "host", host: origin.host } as const)
              : ({ kind: "all" } as const);
        const result = await recordings.removeScope(recordingScope);
        logs = result.deleted;
        active = result.active;
        unclassified = result.unclassified;
      }
      setMessage(
        `Deleted ${commands} command${commands === 1 ? "" : "s"} and ${logs} recording${logs === 1 ? "" : "s"}.` +
          (active ? ` Kept ${active} active recording${active === 1 ? "" : "s"}.` : "") +
          (unclassified
            ? ` Kept ${unclassified} incomplete recording${unclassified === 1 ? "" : "s"} with missing metadata.${origin.host === null ? ` Choose “Everything on this computer” to include ${unclassified === 1 ? "it" : "them"}.` : ""}`
            : ""),
      );
    } catch (error) {
      setMessage(
        `Deletion did not finish. Deleted ${commands} command${commands === 1 ? "" : "s"}. ${messageOf(error)}`,
      );
    } finally {
      setBusy(false);
      setConfirmation(undefined);
    }
  };

  if (origin.host !== null && !host) return <p role="alert">This host is no longer saved.</p>;
  return (
    <>
      {exporting && recordings && (
        <Dialog size="lg" title={"Export a log from " + label} onClose={() => setExporting(false)}>
          <ExportLogs shell={shell} host={origin.host} />
        </Dialog>
      )}
      <h3 className="tm-set-gh">{host ? "Session logs · " + label : "Storage and export"}</h3>
      <section aria-label="History storage" className="tm-set-rows">
        {location && (
          <div className="tm-set-row">
            <div className="tm-set-text">
              <label htmlFor={locationId} className="tm-set-label">
                Location
              </label>
              <p className="tm-set-desc">Folder on this computer.</p>
              <p className="tm-set-meta">
                <span>This device only</span>
              </p>
            </div>
            <input
              id={locationId}
              className="tm-input tm-set-path"
              readOnly
              value={location}
              data-tip={location}
              onFocus={(event) => event.currentTarget.select()}
            />
          </div>
        )}
        {recordings && (
          <div className="tm-set-row">
            <div className="tm-set-text">
              <span className="tm-set-label">Export</span>
              <p className="tm-set-desc">
                {host ? "Session logs for " + label : "Local session logs"}
              </p>
            </div>
            <Button
              icon={<Download />}
              aria-label="Export one log..."
              onClick={() =>
                missing() ? setMessage("This host is no longer saved.") : setExporting(true)
              }
            >
              Export…
            </Button>
          </div>
        )}
        <div className="tm-set-row tm-set-row-center">
          <div className="tm-set-inline">
            <span className="tm-set-label">Delete history</span>
            {origin.host !== null ? (
              <span className="tm-set-desc">{label} only</span>
            ) : (
              <Select
                aria-label="Delete scope"
                className="tm-set-delete-scope"
                value={scope}
                disabled={busy || !!confirmation}
                options={(["tab", "host", "all"] as const).map((item) => ({
                  value: item,
                  label:
                    item === "tab" && origin.tab ? labels.tab + " · " + origin.tab : labels[item],
                }))}
                onChange={(next) => {
                  if (next === "tab" || next === "host" || next === "all") setScope(next);
                }}
              />
            )}
          </div>
          {!confirmation && (
            <Button
              variant="danger"
              aria-label="Delete history and recordings..."
              disabled={busy || !history || (scope === "tab" && !sessionIds.length)}
              onClick={prepare}
            >
              Delete…
            </Button>
          )}
        </div>
        {confirmation && (
          <fieldset aria-label="Confirm deletion" className="tm-set-confirm">
            <p className="tm-set-desc">
              Delete command history and saved recordings for {target}? Active recordings will be
              kept.
            </p>
            <div className="tm-set-actions">
              <Button disabled={busy} onClick={() => setConfirmation(undefined)}>
                Cancel
              </Button>
              <Button variant="danger" disabled={busy} onClick={() => void remove()}>
                Delete for {target}
              </Button>
            </div>
          </fieldset>
        )}
        <output aria-live="polite" className="tm-set-desc">
          {message}
        </output>
      </section>
      {origin.host === null && shell.terminalTools.outputsClient && (
        <FullOutputStorage client={shell.terminalTools.outputsClient} />
      )}
    </>
  );
}

/** Keep the export and its retry mounted without closing Settings and losing pending edits. */
function ExportLogs({ shell, host }: { shell: Workbench; host: string | null }) {
  const [retry, setRetry] = useState<() => void>();
  useEffect(() => {
    if (!retry) return undefined;
    const unsubscribe = shell.vault.subscribe(() => {
      if (!shell.vault.getSnapshot().status?.unlocked) return;
      unsubscribe();
      setRetry(undefined);
      retry();
    });
    return unsubscribe;
  }, [retry, shell]);
  if (!shell.recordings) return null;
  return (
    <>
      <SessionLogsPanel
        exportOnly
        client={shell.recordings}
        host={host}
        onUnlock={(resume) => void shell.vault.retryOrAsk(resume, () => setRetry(() => resume))}
      />
      {retry && (
        <Dialog title="Unlock vault to export" onClose={() => setRetry(undefined)}>
          <Unlock store={shell.vault} />
        </Dialog>
      )}
    </>
  );
}

/** What kept full output takes, and deleting all of it; history entries stay. */
function FullOutputStorage({ client }: { client: CommandOutputsClient }) {
  const [usage, setUsage] = useState<OutputUsageSpec>();
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  useEffect(() => {
    let current = true;
    client.usage().then(
      (next) => {
        if (current) setUsage(next);
      },
      (reason: unknown) => {
        if (current) setMessage(messageOf(reason));
      },
    );
    return () => {
      current = false;
    };
  }, [client]);
  const remove = async () => {
    setBusy(true);
    try {
      const deleted = await client.clear();
      setMessage(`Deleted ${deleted} full output${deleted === 1 ? "" : "s"}.`);
    } catch (error) {
      setMessage(messageOf(error));
    } finally {
      setBusy(false);
      setAsking(false);
    }
    // What is left, whether or not the delete finished.
    client.usage().then(setUsage, () => setUsage(undefined));
  };
  const empty = usage?.files === 0;
  const reason = empty
    ? "No full output is stored"
    : message
      ? "Full output storage could not be checked"
      : "Checking full output storage";
  return (
    <section aria-label="Full output storage" className="tm-set-rows">
      <div className="tm-set-row tm-set-row-center">
        <div className="tm-set-text">
          <span className="tm-set-label">Stored command output</span>
          <p className="tm-set-desc">
            This computer ·{" "}
            {usage
              ? `${usage.files} command${usage.files === 1 ? "" : "s"} · ${sizeText(usage.bytes ?? 0)}`
              : "…"}
          </p>
        </div>
        {!asking && (
          <Button
            variant="danger"
            aria-label="Delete all full output..."
            disabled={busy || !usage || empty}
            reason={busy ? "Deleting full output" : reason}
            onClick={() => {
              setMessage("");
              setAsking(true);
            }}
          >
            Delete…
          </Button>
        )}
      </div>
      {asking && (
        <fieldset aria-label="Confirm full output deletion" className="tm-set-confirm">
          <p className="tm-set-desc">
            Delete all kept command output on this computer? Command history stays.
          </p>
          <div className="tm-set-actions">
            <Button disabled={busy} onClick={() => setAsking(false)}>
              Cancel
            </Button>
            <Button variant="danger" disabled={busy} onClick={() => void remove()}>
              Delete full output
            </Button>
          </div>
        </fieldset>
      )}
      <output aria-live="polite" className="tm-set-desc">
        {message}
      </output>
    </section>
  );
}
