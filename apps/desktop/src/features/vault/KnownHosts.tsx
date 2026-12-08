// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState, useEffect } from "react";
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
    <section aria-label="Known host keys">
      <h4>Known hosts</h4>
      {error && <p role="alert">{error}</p>}
      {!rows ? (
        !error && <p>Reading known hosts...</p>
      ) : rows.length === 0 ? (
        <p>No stored host keys.</p>
      ) : (
        <ul>
          {rows.map((row) => (
            <li key={row.source} className="tm-vault-card">
              <strong>{row.host}</strong>
              <p>
                {row.algorithm} {"\u00b7"} {row.status}
              </p>
              <code>{row.fingerprint}</code>
              <p>{row.source}</p>
              {selected === row ? (
                <div>
                  <p>Remove the stored key for {row.host}?</p>
                  <button
                    className="tm-btn"
                    type="button"
                    disabled={busy}
                    onClick={() => setSelected(undefined)}
                  >
                    Cancel
                  </button>
                  <button
                    className="tm-btn tm-btn-danger"
                    type="button"
                    disabled={busy}
                    onClick={() => void remove(row)}
                  >
                    Confirm remove
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  className="tm-btn"
                  disabled={!row.lineDigest || busy}
                  title={!row.lineDigest ? "Managed by OpenSSH" : undefined}
                  onClick={() => setSelected(row)}
                >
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
