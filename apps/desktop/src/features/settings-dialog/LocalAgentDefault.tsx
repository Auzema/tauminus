// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useState } from "react";
import { Button } from "@/design/index.ts";
import type { AgentsClient, LaunchModeView } from "@/ipc/agents.ts";

export function LocalAgentDefault({ agents }: { agents: () => Promise<AgentsClient> }) {
  const [mode, setMode] = useState<LaunchModeView>();
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const readDefault = useCallback(
    (signal?: AbortSignal) =>
      agents()
        .then((client) => client.hostMode(null))
        .then(
          (value) => {
            if (!signal?.aborted) {
              setMode(value);
              setError("");
            }
          },
          () => {
            if (!signal?.aborted) {
              setMode(undefined);
              setError("Could not read the launch default for This computer.");
            }
          },
        ),
    [agents],
  );
  useEffect(() => {
    const controller = new AbortController();
    void readDefault(controller.signal);
    return () => controller.abort();
  }, [readDefault]);

  async function supervise() {
    setSaving(true);
    setError("");
    try {
      const client = await agents();
      const saved = await client.setHostMode(null, "supervised");
      setMode(saved);
      if (saved !== "supervised") setError("The launch default is still Full access.");
    } catch {
      setMode(undefined);
      setError("Could not confirm the saved launch default.");
    } finally {
      setSaving(false);
    }
  }

  return (
    <section aria-label="Local agent launch default">
      <h3>Launch default for This computer</h3>
      {mode ? (
        <output>{mode === "supervised" ? "Supervised" : "Full access"}</output>
      ) : (
        !error && <output>Reading the launch default…</output>
      )}
      {mode === "fullAccess" && (
        <>
          <p>
            Switch to Supervised for new launches and resumes. Running processes keep their launch
            mode.
          </p>
          <Button size="sm" disabled={saving} onClick={() => void supervise()}>
            Use Supervised by default
          </Button>
        </>
      )}
      {error && <p role="alert">{error}</p>}
      {!mode && error && (
        <Button
          size="sm"
          onClick={() => {
            setError("");
            void readDefault();
          }}
        >
          Retry
        </Button>
      )}
    </section>
  );
}
