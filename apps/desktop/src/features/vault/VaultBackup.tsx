// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState } from "react";
import { Button } from "@/design/Button.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import type { VaultStore } from "./vault-store.ts";

export function VaultBackup({ store, exists }: { store: VaultStore; exists: boolean }) {
  const [action, setAction] = useState<"backup" | "restore">();
  const [password, setPassword] = useState("");
  const [current, setCurrent] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState("");
  const close = () => {
    setAction(undefined);
    setPassword("");
    setCurrent("");
  };
  const restore = action === "restore";
  async function submit() {
    if (busy) return;
    setBusy(true);
    setMessage("");
    try {
      const done = restore
        ? await store.restoreBackup(password, exists ? current : null)
        : await store.saveBackup(password);
      close();
      if (done)
        setMessage(
          restore
            ? "Restore is ready. Quit Tauminus and open it again to use the restored settings and vault."
            : "Protected backup saved.",
        );
    } catch (error) {
      setMessage(messageOf(error));
    } finally {
      setPassword("");
      setCurrent("");
      setBusy(false);
    }
  }
  return (
    <section aria-label="Settings and vault backup" className="mt-3 space-y-2">
      {action ? (
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          <p>
            {restore
              ? "Restore replaces this device’s settings and personal vault on the next launch. Back up your current vault first. Local history and recordings need their original vault keys."
              : "The backup contains your settings and personal vault records, encrypted with your vault’s master password. Keep that password to restore it."}
          </p>
          <label>
            {restore ? "Backup master password" : "Vault master password"}
            <input
              required
              disabled={busy}
              type="password"
              autoComplete="off"
              className="tm-input"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
            />
          </label>
          {restore && exists && (
            <label>
              Current vault master password
              <input
                required
                disabled={busy}
                type="password"
                autoComplete="off"
                className="tm-input"
                value={current}
                onChange={(e) => setCurrent(e.target.value)}
              />
            </label>
          )}
          <div className="flex gap-2">
            <Button type="submit" busy={busy}>
              {restore ? "Choose backup to restore…" : "Choose backup destination…"}
            </Button>
            <Button disabled={busy} onClick={close}>
              Cancel
            </Button>
          </div>
        </form>
      ) : (
        <div className="flex flex-wrap gap-2">
          {exists && (
            <Button
              onClick={() => {
                setMessage("");
                setAction("backup");
              }}
            >
              Back up settings and vault…
            </Button>
          )}
          <Button
            onClick={() => {
              setMessage("");
              setAction("restore");
            }}
          >
            Restore settings and vault…
          </Button>
        </div>
      )}
      {message && <output>{message}</output>}
    </section>
  );
}
