// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState, type FormEvent } from "react";
import { Button, TextInput } from "@/design/index.ts";
import { managedServiceSettings } from "@/ipc/managed-machines.ts";

export function ManagedServiceSettings() {
  const [draft, setDraft] = useState("");
  const [ready, setReady] = useState(false);
  const [saving, setSaving] = useState(false);
  const [notice, setNotice] = useState("");

  useEffect(() => {
    let current = true;
    void managedServiceSettings.read().then(
      ({ endpoint }) => {
        if (current) {
          setDraft(endpoint ?? "");
          setReady(true);
        }
      },
      () => {
        if (current) {
          setNotice(
            "The configured endpoint could not be read. Enter a valid operator URL or clear the selection.",
          );
          setReady(true);
        }
      },
    );
    return () => {
      current = false;
    };
  }, []);

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!ready || saving) return;
    setSaving(true);
    try {
      const { endpoint } = await managedServiceSettings.save(draft.trim() || null);
      setDraft(endpoint ?? "");
      setNotice(endpoint ? "Managed VM endpoint saved." : "Managed VM endpoint cleared.");
    } catch {
      setNotice(
        "Could not save the endpoint. Use an HTTPS operator URL or an HTTP loopback address.",
      );
    } finally {
      setSaving(false);
    }
  }

  return (
    <form aria-label="Managed VM service" onSubmit={(event) => void save(event)}>
      <label htmlFor="managed-vm-endpoint">Managed VM service endpoint</label>
      <p id="managed-vm-endpoint-help" className="tm-set-note">
        Enter the base URL of your hosted or self-hosted operator. Clear this field and save to
        prevent new managed VM launches. At startup, Tauminus can still contact previously used
        operators to check for outstanding leases.
      </p>
      <TextInput
        id="managed-vm-endpoint"
        aria-describedby="managed-vm-endpoint-help"
        value={draft}
        disabled={!ready || saving}
        onChange={(event) => {
          setDraft(event.currentTarget.value);
          setNotice("");
        }}
      />
      <Button type="submit" disabled={!ready || saving}>
        Save endpoint
      </Button>
      {notice && <output>{notice}</output>}
    </form>
  );
}
