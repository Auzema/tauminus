// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useState } from "react";
import { Refresh } from "@/design/icons.tsx";
import { Button } from "@/design/index.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";
import { Pill } from "./parts.tsx";
import type { AgentsClient, LaunchModeView } from "@/ipc/agents.ts";

const modeLabels = { supervised: "Supervised", fullAccess: "Full access" };

type LocalDefault = { client: AgentsClient; mode: LaunchModeView };

// The native dialog can outlive the Settings row that opened it.
const pendingChanges = new WeakMap<AgentsClient, Promise<LaunchModeView>>();

function requestMode(client: AgentsClient, mode: LaunchModeView) {
  const pending = pendingChanges.get(client);
  if (pending) return pending;
  const change = client.setHostMode(null, mode).finally(() => pendingChanges.delete(client));
  pendingChanges.set(client, change);
  return change;
}

async function readMode(client: AgentsClient): Promise<LocalDefault> {
  // Even when the reply is lost, a fresh read can recover the recorded mode.
  await pendingChanges.get(client)?.catch(() => undefined);
  return { client, mode: await client.hostMode(null) };
}

export function LocalAgentDefault({ agents }: { agents: () => Promise<AgentsClient> }) {
  const [saved, setSaved] = useState<LocalDefault>();
  const mode = saved?.mode;
  const [error, setError] = useState("");
  const [saving, setSaving] = useState(false);
  const readDefault = useCallback(
    (signal?: AbortSignal) =>
      agents()
        .then(readMode)
        .then(
          (current) => {
            if (!signal?.aborted) {
              setSaved(current);
              setError("");
            }
          },
          () => {
            if (!signal?.aborted) {
              setSaved(undefined);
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

  async function changeDefault() {
    setSaving(true);
    try {
      if (!saved) {
        await readDefault();
        return;
      }
      setError("");
      const requested = saved.mode === "supervised" ? "fullAccess" : "supervised";
      const current = await requestMode(saved.client, requested);
      setSaved({ client: saved.client, mode: current });
      if (current !== requested) {
        setError(`The launch default is still ${modeLabels[current]}.`);
      }
    } catch (cause) {
      if (
        saved?.mode === "supervised" &&
        cause instanceof SessionCommandError &&
        cause.code === "cancelled"
      ) {
        return;
      }
      setSaved(undefined);
      setError("Could not confirm the saved launch default.");
    } finally {
      setSaving(false);
    }
  }

  return (
    <section aria-label="Local agent launch default" className="tm-set-row tm-set-row-center">
      <div className="tm-set-text">
        <span className="tm-set-label">Launch mode</span>
        <p className="tm-set-desc tm-set-agent-mode-desc">
          In Supervised mode, Antigravity runs in a sandbox. Full access lets local agents run tools
          without approval and skips the Codex and Antigravity sandboxes. Running agents keep their
          launch mode. Closing an agent's terminal ends its process.
        </p>
        {error && (
          <p role="alert" className="tm-set-error">
            {error}
          </p>
        )}
      </div>
      <div className="tm-set-ctl tm-set-ctl-row">
        {mode ? (
          <Pill tone={mode === "supervised" ? "ok" : "warn"}>{modeLabels[mode]}</Pill>
        ) : (
          !error && <span className="tm-set-desc">Reading the launch default…</span>
        )}
        {(mode || error) && (
          <Button
            size="sm"
            variant={mode === "fullAccess" ? "primary" : "secondary"}
            busy={saving}
            icon={!mode && <Refresh />}
            onClick={() => void changeDefault()}
          >
            {mode === "supervised"
              ? "Request Full access…"
              : mode === "fullAccess"
                ? "Use Supervised by default"
                : "Retry"}
          </Button>
        )}
      </div>
    </section>
  );
}
