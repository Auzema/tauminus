// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import type { AgentsClient } from "@/ipc/agents.ts";

export function HookEntries({
  agents,
  host,
  label,
}: {
  agents: (() => Promise<AgentsClient>) | undefined;
  host: string | null;
  label: string;
}) {
  const [rows, setRows] = useState<Awaited<ReturnType<AgentsClient["hookEntries"]>> | undefined>(
    agents ? undefined : [],
  );
  const [error, setError] = useState("");
  const [asking, setAsking] = useState<string>();
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let current = true;
    if (agents)
      void agents()
        .then((c) => c.hookEntries(host))
        .then((r) => {
          if (current) setRows(r);
        })
        .catch((e: unknown) => {
          if (current) setError(String(e));
        });
    return () => {
      current = false;
    };
  }, [agents, host]);
  const remove = async (id: string) => {
    if (!agents || busy) return;
    setBusy(true);
    setError("");
    try {
      const c = await agents();
      await c.removeHook(host, id);
      setRows((old) => old?.filter((r) => r.id !== id));
      setAsking(undefined);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <section aria-label="Hook entries">
      <h3>Hook entries</h3>
      {error && <p role="alert">{error}</p>}
      {rows === undefined ? (
        !error && <p>Loading hook entries...</p>
      ) : rows.length === 0 ? (
        <p>No entries added. The supported agents use per-run settings.</p>
      ) : (
        <ul>
          {rows.map((r) => (
            <li key={r.id}>
              <strong>{r.agent}</strong> <code>{r.file}</code>
              <pre>{r.line}</pre>
              {!r.confirmed ? (
                <p>
                  Ownership is unconfirmed. Check this file on {label} before changing the entry.
                </p>
              ) : asking === r.id ? (
                <fieldset aria-label="Confirm hook removal">
                  <legend>Remove this entry from {label}?</legend>
                  <button type="button" disabled={busy} onClick={() => setAsking(undefined)}>
                    Cancel
                  </button>
                  <button type="button" disabled={busy} onClick={() => void remove(r.id)}>
                    Confirm removal
                  </button>
                </fieldset>
              ) : (
                <button type="button" disabled={busy} onClick={() => setAsking(r.id)}>
                  Remove
                </button>
              )}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}
