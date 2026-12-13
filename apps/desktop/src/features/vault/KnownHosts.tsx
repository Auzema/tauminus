// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState, useEffect } from "react";
import { Button, IconButton } from "@/design/Button.tsx";
import { Server, Trash } from "@/design/icons.tsx";
import type { VaultStore } from "./vault-store.ts";
import type { KnownHostView } from "@/ipc/vault.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";

export function KnownHosts({ store }: { store: VaultStore }) {
  const [rows, setRows] = useState<KnownHostView[]>();
  const [error, setError] = useState("");
  const [selected, setSelected] = useState<KnownHostView>();
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    let current = true;
    void store.knownHosts().then(
      (result) => {
        if (current) setRows(result);
      },
      (e) => {
        if (current) setError(messageOf(e));
      },
    );
    return () => {
      current = false;
    };
  }, [store]);
  async function remove(row: KnownHostView) {
    if (!row.lineDigest) return;
    setBusy(true);
    setError("");
    try {
      await store.removeKnownHost(row.line, row.lineDigest);
    } catch (e) {
      setError(messageOf(e));
    } finally {
      try {
        setRows(await store.knownHosts());
      } catch (e) {
        setError(messageOf(e));
      }
      setSelected(undefined);
      setBusy(false);
    }
  }
  return (
    <section className="tm-vault" aria-label="Known host keys">
      <header>
        <Server />
        <h4>Known hosts</h4>
        {rows && <span className="tm-vault-scope">{rows.length} stored</span>}
      </header>
      {error && (
        <p role="alert" className="tm-keys-error">
          {error}
        </p>
      )}
      {!rows ? (
        !error && <p className="tm-keys-hint">Reading known hosts…</p>
      ) : rows.length === 0 ? (
        <div className="tm-keys-empty">
          <Server />
          <span>No stored host keys.</span>
        </div>
      ) : (
        <ul className="tm-keys-rows">
          {rows.map((row) => (
            <li key={row.source}>
              <div className="tm-keys-rowline">
                <Server />
                <span>
                  <strong>{row.host}</strong>
                  <small>
                    {row.algorithm} {"\u00b7"}{" "}
                    <span className={statusClass(row.status)}>{row.status}</span> {"\u00b7"}{" "}
                    {row.source}
                  </small>
                </span>
                <code className="tm-keys-chip" data-tip={row.fingerprint}>
                  {row.fingerprint}
                </code>
                {selected !== row && (
                  <IconButton
                    label="Remove"
                    {...(!row.lineDigest ? { reason: "Managed by OpenSSH" } : {})}
                    variant="danger"
                    disabled={!row.lineDigest || busy}
                    icon={<Trash />}
                    onClick={() => setSelected(row)}
                  />
                )}
              </div>
              {selected === row && (
                <div className="tm-keys-confirm">
                  <p>Remove the stored key for {row.host}?</p>
                  <div className="tm-keys-actions">
                    <Button size="sm" disabled={busy} onClick={() => setSelected(undefined)}>
                      Cancel
                    </Button>
                    <Button
                      size="sm"
                      variant="danger"
                      icon={<Trash />}
                      disabled={busy}
                      onClick={() => void remove(row)}
                    >
                      Confirm remove
                    </Button>
                  </div>
                </div>
              )}
            </li>
          ))}
        </ul>
      )}
    </section>
  );
}

/** Trusted green, revoked or changed red, anything else amber. */
function statusClass(status: string) {
  if (/^trusted/i.test(status)) return "tm-keys-st-ok";
  if (/revoked|changed|mismatch/i.test(status)) return "tm-keys-st-bad";
  return "tm-keys-st-warn";
}
