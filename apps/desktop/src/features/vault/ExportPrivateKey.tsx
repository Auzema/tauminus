// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useRef, useState } from "react";
import type { IdentityView } from "@/ipc/vault.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import type { VaultStore } from "./vault-store.ts";

export function ExportPrivateKey({
  identity,
  store,
}: {
  identity: IdentityView;
  store: VaultStore;
}) {
  const [asking, setAsking] = useState(false);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const password = useRef<HTMLInputElement>(null);
  return (
    <div>
      {asking ? (
        <form
          aria-label="Export private key"
          onSubmit={(event) => {
            event.preventDefault();
            const field = password.current;
            if (busy || !field?.value) return;
            const current = field.value;
            field.value = "";
            setAsking(false);
            setBusy(true);
            void store
              .exportPrivateKey(identity, current)
              .then((saved) => setMessage(saved ? "Private key exported." : "Export cancelled."))
              .catch((failure: unknown) => setMessage(messageOf(failure)))
              .finally(() => setBusy(false));
          }}
        >
          <p>
            Identity ID <code>{identity.id}</code>
          </p>
          <label>
            Current vault master password
            <input
              ref={password}
              type="password"
              autoComplete="current-password"
              required
              className="tm-input"
            />
          </label>
          <button className="tm-btn" type="submit">
            Continue export
          </button>
          <button className="tm-btn" type="button" onClick={() => setAsking(false)}>
            Cancel
          </button>
        </form>
      ) : (
        <button
          className="tm-btn"
          type="button"
          disabled={busy}
          onClick={() => {
            setMessage("");
            setAsking(true);
          }}
        >
          Export private key
        </button>
      )}
      {message && <output>{message}</output>}
    </div>
  );
}
