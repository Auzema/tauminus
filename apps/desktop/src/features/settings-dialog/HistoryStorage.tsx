// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";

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
    <section aria-label="History storage" className="tm-set-section">
      <h3>Storage</h3>
      {location && (
        <p>
          Storage location <code>{location}</code>
        </p>
      )}
      {recordings && (
        <button
          className="tm-btn"
          onClick={() => shell.hostActions.openTerminalTools("Session logs", origin.host)}
        >
          Export one log...
        </button>
      )}
      <label>
        Delete scope{" "}
        <select
          className="tm-input"
          value={scope}
          disabled={busy || !!confirmation}
          onChange={(event) => {
            const next = event.target.value;
            if (next === "tab" || next === "host" || next === "all") setScope(next);
          }}
        >
          {(["tab", "host", "all"] as const).map((item) => (
            <option key={item} value={item}>
              {labels[item]}
            </option>
          ))}
        </select>
      </label>
      {confirmation ? (
        <fieldset aria-label="Confirm deletion">
          <p>
            Delete command history and saved recordings for {target}? Active recordings will be
            kept.
          </p>
          <button className="tm-btn tm-btn-danger" disabled={busy} onClick={() => void remove()}>
            Delete for {target}
          </button>
          <button className="tm-btn" disabled={busy} onClick={() => setConfirmation(undefined)}>
            Cancel
          </button>
        </fieldset>
      ) : (
        <button
          className="tm-btn tm-btn-danger"
          disabled={busy || !history || (scope === "tab" && !sessionIds.length)}
          onClick={prepare}
        >
          Delete history and recordings...
        </button>
      )}
      <output aria-live="polite">{message}</output>
    </section>
  );
}
