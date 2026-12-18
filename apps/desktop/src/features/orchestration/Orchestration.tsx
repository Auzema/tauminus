// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { Button, Dialog } from "@/design/index.ts";
import { History, Info, UserMark } from "@/design/icons.tsx";
import { isProd } from "@/features/hosts/hosts-store.ts";
import { linkIsUp } from "@/features/hosts/inventory-store.ts";
import type { ProjectView } from "@/ipc/index.ts";
import { LocalAgentDefault } from "@/features/settings-dialog/LocalAgentDefault.tsx";
import "@/features/settings-dialog/settings-dialog.css";
import { CliSettings, useCatalog } from "./Catalog.tsx";
import { active, Runs, useRuns } from "./Runs.tsx";
import { finishWelcome, shouldWelcome } from "./first-run.ts";
import type { Destination, Host } from "./plan.ts";
import "./orchestration.css";

type Page = "accounts" | "runs";
const guide = [
  {
    title: "Welcome to Tauminus Studio",
    page: "runs",
    text: "Open a local agent from New tab → Coding agents. It can delegate work in this folder or in a saved project on a connected SSH host.",
  },
  {
    title: "Check your CLIs",
    page: "accounts",
    text: "Check roles in CLIs & accounts for each host. Enabled parents can start workers automatically. Workers may edit files, use tools and incur provider charges. Each CLI still enforces its own permissions.",
  },
  {
    title: "Delegate from your agent tab",
    page: "runs",
    text: "Try “Use the TAUMINUS_WORKER helper to split this review among three Gemini workers and report back.” In Agents, select the parent, then a worker to view its terminal, answer a prompt or stop it.",
  },
] as const;

export default function Orchestration({
  shell,
  project,
  onClose,
  selection,
  openGuide = false,
}: {
  shell: Workbench;
  project: ProjectView | undefined;
  onClose: () => void;
  openGuide?: boolean;
  selection?: { runId: string; node: number };
}) {
  const links = useSyncExternalStore(shell.subscribe, () => shell.getState().hostLinks);
  const saved = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const hosts: Destination[] = [
    { id: null, name: "This computer", connected: true, prod: false },
    ...saved.view.hosts
      .filter((h) => h.protocol === "ssh")
      .map((h) => ({
        id: h.id,
        name: h.label,
        connected: linkIsUp(links.get(h.id)),
        prod: isProd(h),
      })),
  ];
  const storage = shell.orchestrationStorage;
  const [settingsHost, setSettingsHost] = useState<Host>(project?.host ?? null);
  const [page, setPage] = useState<Page>("runs");
  const [tour, setTour] = useState(() =>
    openGuide || (!selection && shouldWelcome(storage)) ? 0 : -1,
  );
  const [runId, setRunId] = useState<string | undefined>(selection?.runId);
  const state = useCatalog(shell.preflight, settingsHost, storage);
  const runs = useRuns();
  const current = runs.runs.filter(active).length;
  const step = guide[tour];

  function dismissGuide() {
    if (step) finishWelcome(storage);
    setTour(-1);
  }

  function showStep(number: number) {
    const next = guide[number];
    if (!next) {
      dismissGuide();
      if (openGuide) onClose();
      return;
    }
    setTour(number);
    setPage(next.page);
  }

  return (
    <Dialog title="Agent runs and CLIs" size="lg" className="orchestra" onClose={onClose}>
      <nav className="orchestra-nav" aria-label="Orchestration">
        <Button
          icon={<History />}
          size="sm"
          variant="ghost"
          aria-pressed={page === "runs"}
          onClick={() => {
            dismissGuide();
            setPage("runs");
          }}
        >
          {current ? "Runs (" + current + ")" : "Runs"}
        </Button>
        <Button
          icon={<UserMark />}
          size="sm"
          variant="ghost"
          aria-pressed={page === "accounts"}
          onClick={() => {
            dismissGuide();
            setPage("accounts");
          }}
        >
          CLIs &amp; accounts
        </Button>
        <Button
          icon={<Info />}
          size="sm"
          className="ml-auto"
          variant="ghost"
          onClick={() => showStep(0)}
        >
          Guide
        </Button>
      </nav>
      {step && (
        <section className="orchestra-guide tm-scroll-page" aria-label="Orchestration guide">
          <div className="mr-auto" aria-live="polite">
            <strong>
              {tour + 1} of {guide.length} / {step.title}
            </strong>
            <p>{step.text}</p>
          </div>
          <div className="flex items-center gap-1">
            <Button variant="ghost" size="sm" onClick={() => showStep(-1)}>
              Skip
            </Button>
            {tour > 0 && (
              <Button size="sm" variant="ghost" onClick={() => showStep(tour - 1)}>
                Back
              </Button>
            )}
            <Button size="sm" data-autofocus onClick={() => showStep(tour + 1)}>
              {tour === guide.length - 1 ? "Finish" : "Next"}
            </Button>
          </div>
        </section>
      )}
      {page === "accounts" && (
        <CliSettings state={state} hosts={hosts} change={setSettingsHost}>
          {settingsHost === null && shell.agents && <LocalAgentDefault agents={shell.agents} />}
        </CliSettings>
      )}
      {page === "runs" && (
        <Runs
          initialNode={selection?.runId === runId ? (selection?.node ?? 0) : 0}
          state={runs}
          selected={runId}
          pick={setRunId}
          hosts={hosts}
        />
      )}
    </Dialog>
  );
}
