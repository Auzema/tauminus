// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState, type FormEvent } from "react";
import { Button, TextInput } from "@/design/index.ts";
import { managedServiceSettings } from "@/ipc/managed-machines.ts";

const MANAGED_HELP = "Operator URL for managed VMs. Empty stops new launches.";
/** Who the app still contacts with the field empty, on a line of its own. */
const MANAGED_LEASES = "Operators used before are still asked about open leases at startup.";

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

  // One setting row, as the others on the page: label, one line, the field at the right.
  return (
    <form
      className="tm-set-row"
      aria-label="Managed VM service"
      onSubmit={(event) => void save(event)}
    >
      <div className="tm-set-text">
        <label className="tm-set-label" htmlFor="managed-vm-endpoint">
          Managed VM service endpoint
        </label>
        <p id="managed-vm-endpoint-help" className="tm-set-desc">
          {MANAGED_HELP}
        </p>
        <p className="tm-set-meta">{MANAGED_LEASES}</p>
        {notice && <output className="tm-set-meta">{notice}</output>}
      </div>
      <div className="tm-set-ctl">
        {/* A field and its own button, not the row's link-styled scope action. */}
        <span className="tm-set-field-row">
          <TextInput
            id="managed-vm-endpoint"
            aria-describedby="managed-vm-endpoint-help"
            placeholder="https://"
            value={draft}
            disabled={!ready || saving}
            onChange={(event) => {
              setDraft(event.currentTarget.value);
              setNotice("");
            }}
          />
          <Button type="submit" disabled={!ready || saving}>
            Save
          </Button>
        </span>
      </div>
    </form>
  );
}
