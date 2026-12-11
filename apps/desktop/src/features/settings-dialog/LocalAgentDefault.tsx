// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useState } from "react";
import { Refresh } from "@/design/icons.tsx";
import { Button } from "@/design/index.ts";
import { InfoTip, Pill } from "./parts.tsx";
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
    <section aria-label="Local agent launch default" className="tm-set-row tm-set-row-center">
      <div className="tm-set-text">
        <span className="tm-set-label tm-set-label-tip">
          Launch mode
          <InfoTip text="How new agent launches and resumes on This computer start. Running processes keep their launch mode." />
        </span>
        <p className="tm-set-meta">
          <span>This computer</span>
        </p>
        {error && (
          <p role="alert" className="tm-set-error">
            {error}
          </p>
        )}
      </div>
      <div className="tm-set-ctl tm-set-ctl-row">
        {mode ? (
          <Pill tone={mode === "supervised" ? "ok" : "warn"}>
            {mode === "supervised" ? "Supervised" : "Full access"}
          </Pill>
        ) : (
          !error && <span className="tm-set-desc">Reading the launch default…</span>
        )}
        {mode === "fullAccess" && (
          <Button size="sm" variant="primary" disabled={saving} onClick={() => void supervise()}>
            Use Supervised by default
          </Button>
        )}
        {!mode && error && (
          <Button
            size="sm"
            icon={<Refresh />}
            onClick={() => {
              setError("");
              void readDefault();
            }}
          >
            Retry
          </Button>
        )}
      </div>
    </section>
  );
}
