// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState } from "react";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { AgentMark } from "@/design/icons.tsx";
import { Button } from "@/design/index.ts";
import type { AgentsClient } from "@/ipc/agents.ts";

import { Pill } from "@/design/Pill.tsx";
import { Chip, Item, SectionHead } from "./parts.tsx";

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
  const [removed, setRemoved] = useState(false);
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
      setRemoved(true);
      setAsking(undefined);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };
  // Nothing added and nothing wrong: the page says nothing about hooks, unless
  // the last entry was just removed here, which the section confirms.
  if (rows?.length === 0 && !error && !removed) return null;
  return (
    <section aria-label="Hook entries">
      <SectionHead
        title="Hook entries"
        tip={`Lines Tauminus added to an agent's own settings on ${label}. The supported agents use per-run settings instead.`}
      />
      {error && (
        <p role="alert" className="tm-set-error">
          {error}
        </p>
      )}
      {rows === undefined ? (
        !error && <p className="tm-set-hint">Loading hook entries…</p>
      ) : rows.length === 0 ? (
        <output className="tm-set-meta">Entry removed.</output>
      ) : (
        <ul className="tm-set-items">
          {rows.map((r) => (
            <Item
              key={r.id}
              icon={<AgentIcon agent={r.agent} fallback={<AgentMark />} />}
              name={r.agent}
              chips={<Chip tip={r.file}>{r.file.split(/[\\/]/u).at(-1)}</Chip>}
              sub={r.line}
              tip={r.line}
              status={
                r.confirmed ? undefined : (
                  <Pill
                    tone="warn"
                    tip={`Ownership is unconfirmed. Check this file on ${label} before changing the entry.`}
                  >
                    Unconfirmed
                  </Pill>
                )
              }
              actions={
                !r.confirmed ? undefined : asking === r.id ? (
                  <fieldset aria-label="Confirm hook removal" className="tm-set-confirm-row">
                    <legend className="tm-sr">Remove this entry from {label}?</legend>
                    <Button size="sm" disabled={busy} onClick={() => setAsking(undefined)}>
                      Cancel
                    </Button>
                    <Button
                      size="sm"
                      variant="danger"
                      disabled={busy}
                      onClick={() => void remove(r.id)}
                    >
                      Confirm removal
                    </Button>
                  </fieldset>
                ) : (
                  <Button size="sm" disabled={busy} onClick={() => setAsking(r.id)}>
                    Remove
                  </Button>
                )
              }
            />
          ))}
        </ul>
      )}
    </section>
  );
}
