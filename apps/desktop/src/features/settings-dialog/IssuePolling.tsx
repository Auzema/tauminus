// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useId, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/index.ts";
import { providerNames } from "@/features/agents/issue-polling.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import type { ProjectView } from "@/ipc/projects.ts";
import { polling, type PollProvider, type PollTarget } from "@/ipc/polling.ts";

function Subscription({
  provider,
  projects,
  describedBy,
}: {
  describedBy: string;
  provider: PollProvider;
  projects: readonly ProjectView[];
}) {
  const [saved, setSaved] = useState<PollTarget | null>();
  const [source, setSource] = useState("");
  const [projectId, setProject] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const name = providerNames[provider];
  useEffect(() => {
    let live = true;
    void polling.target(provider).then(
      (value) => {
        if (live) setSaved(value);
      },
      (reason: unknown) => {
        if (live) setError(messageOf(reason));
      },
    );
    return () => {
      live = false;
    };
  }, [provider]);

  async function change(target: PollTarget | null) {
    setBusy(true);
    setError("");
    try {
      await polling.configure(provider, target);
      setSaved(target);
    } catch (reason) {
      setError(messageOf(reason));
    } finally {
      setBusy(false);
    }
  }

  return (
    <fieldset disabled={busy || saved === undefined}>
      <legend>{name}</legend>
      {saved ? (
        <>
          <p>
            {saved.source} →{" "}
            {projects.find((p) => p.id === saved.projectId)?.name ?? "Unavailable project"}
          </p>
          <Button size="sm" onClick={() => void change(null)}>
            Stop {name} polling
          </Button>
        </>
      ) : (
        <>
          <label>
            {provider === "github" ? "GitHub owner/repository" : "Linear project UUID"}
            <input
              value={source}
              maxLength={160}
              onChange={(e) => setSource(e.currentTarget.value)}
            />
          </label>
          <label>
            Local project
            <select value={projectId} onChange={(e) => setProject(e.currentTarget.value)}>
              <option value="">Choose a project</option>
              {projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name} — {p.path}
                </option>
              ))}
            </select>
          </label>
          <Button
            size="sm"
            aria-describedby={describedBy}
            disabled={!source.trim() || !projects.some((p) => p.id === projectId)}
            onClick={() => void change({ source: source.trim(), projectId })}
          >
            Enable {name} polling
          </Button>
        </>
      )}
      {error && <p role="alert">{error}</p>}
    </fieldset>
  );
}

export function IssuePolling({ shell }: { shell: Workbench }) {
  const disclosureId = useId();
  const snapshot = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const projects = snapshot.projects.filter((p) => p.host === null && !p.home);
  return (
    <section aria-label="Local issue polling">
      <h3>Local issue polling</h3>
      <p id={disclosureId}>
        While the app is open, your CLI reads each new issue reference and author ID once a minute.
        Issues opened by the account signed in at setup start Claude Code in Supervised mode in the
        selected project. Tauminus saves the source, account ID, local project and last checked
        position on this device. Stopping polling clears this subscription. Your CLI stays signed
        in.
      </p>
      <Subscription provider="github" projects={projects} describedBy={disclosureId} />
      <Subscription provider="linear" projects={projects} describedBy={disclosureId} />
    </section>
  );
}
