// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useId, useState } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { Button, Select } from "@/design/index.ts";
import { Download } from "@/design/icons.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { sizeText } from "@/features/command-output/records.ts";
import type { CommandOutputsClient, OutputUsageSpec } from "@/ipc/index.ts";

type Scope = "tab" | "host" | "all";
const labels = { tab: "This tab", host: "This host", all: "Everything on this computer" } as const;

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
    const tab = shell.workspace.activeTab;
    const host = hostId ?? shell.hostActions.focusedHost()?.id ?? null;
    const label =
      shell.hosts.getSnapshot().view.hosts.find((item) => item.id === host)?.label ??
      "This computer";
    const sessions = tab ? shell.terminalTools.historySessionsForTab(tab) : Promise.resolve([]);
    return {
      host,
      label,
      tab: tab?.name || (tab ? shell.tabNames.getSnapshot().get(tab.id) : undefined),
      sessions,
    };
  });
  const [scope, setScope] = useState<Scope>("tab");
  const [location, setLocation] = useState("");
  const [sessionIds, setSessionIds] = useState<readonly string[]>([]);
  const [confirmation, setConfirmation] = useState<Scope>();
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const locationId = useId();
  useEffect(() => {
    let current = true;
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
        ? `This host (${origin.label})`
        : labels.all;
  const prepare = () => {
    if (!history || (scope === "tab" && !sessionIds.length)) return;
    setMessage("");
    setConfirmation(scope);
  };
  const remove = async () => {
    if (!confirmation || !history) return;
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
            ? ` Kept ${unclassified} incomplete recording${unclassified === 1 ? "" : "s"} with missing metadata. Choose “Everything on this computer” to include ${unclassified === 1 ? "it" : "them"}.`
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

  return (
    <>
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
                One session log at a time. Secrets typed at sign-in prompts are never recorded.
              </p>
            </div>
            <Button
              icon={<Download />}
              aria-label="Export one log..."
              onClick={() => shell.hostActions.openTerminalTools("Session logs", origin.host)}
            >
              Export…
            </Button>
          </div>
        )}
        <div className="tm-set-row tm-set-row-center">
          <div className="tm-set-inline">
            <span className="tm-set-label">Delete history</span>
            <span className="tm-set-desc">Scope</span>
            <Select
              aria-label="Delete scope"
              className="tm-set-delete-scope"
              value={scope}
              disabled={busy || !!confirmation}
              options={(["tab", "host", "all"] as const).map((item) => ({
                value: item,
                label: labels[item],
              }))}
              onChange={(next) => {
                if (next === "tab" || next === "host" || next === "all") setScope(next);
              }}
            />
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
      {shell.terminalTools.outputsClient && (
        <FullOutputStorage client={shell.terminalTools.outputsClient} />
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
  return (
    <section aria-label="Full output storage" className="tm-set-rows">
      <div className="tm-set-row tm-set-row-center">
        <div className="tm-set-text">
          <span className="tm-set-label">Full output</span>
          <p className="tm-set-desc">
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
          <p className="tm-set-desc">Delete all kept full output? Command history stays.</p>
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
