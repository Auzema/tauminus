// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useRef, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { Button, Checkbox, Dialog } from "@/design/index.ts";
import {
  ArrowLeft,
  ArrowRight,
  History,
  Info,
  Play,
  TunnelMark,
  UserMark,
} from "@/design/icons.tsx";
import { isProd, messageOf } from "@/features/hosts/hosts-store.ts";
import { linkIsUp } from "@/features/hosts/inventory-store.ts";
import type { ProjectView } from "@/ipc/index.ts";
import { startOrchestra, type OrchestraTarget } from "@/ipc/orchestra.ts";
import { LocalAgentDefault } from "@/features/settings-dialog/LocalAgentDefault.tsx";
import "@/features/settings-dialog/settings-dialog.css";
import { CliSettings, useCatalog } from "./Catalog.tsx";
import { Team } from "./Team.tsx";
import { active, Runs, useRuns } from "./Runs.tsx";
import {
  agentName,
  catalog,
  defaultTarget,
  guideKey,
  issue,
  planOf,
  readPreferences,
  roleName,
  taskIssue,
  type Destination,
  type Host,
} from "./plan.ts";
import "./orchestration.css";

type Page = "team" | "accounts" | "runs" | "review";
const guide = [
  {
    title: "Welcome to Tauminus Studio",
    page: "team",
    role: 0,
    text: "Manage terminals, projects and coding agents across your PC and each connected SSH host. Start in Home with New tab → Coding agents → Claude Code. You can delegate directly from that tab or build a team here.",
  },
  {
    title: "Choose CLIs for this host",
    page: "accounts",
    role: 0,
    text: "Scan each host and choose Parent, Worker or Both. Details shows login, models and providers. Full access needs local confirmation. Reopen your parent tab after enabling it.",
  },
  {
    title: "Give the parent a goal",
    page: "team",
    role: 0,
    text: "Try “Use Tauminus to split this review among three Gemini workers. Choose a model for each task and report back.” Claude can discover Gemini models through Antigravity (agy).",
  },
  {
    title: "Split the work",
    page: "team",
    role: 1,
    text: "Use Team to choose workers yourself, or let your parent assign up to six. For remote work, select a project on each connected SSH host. Use separate worktrees for parallel edits.",
  },
  {
    title: "Review and follow the run",
    page: "runs",
    role: 1,
    text: "Review the team and any fallback providers before starting. In Runs, stop a worker, compare replies and diffs, or send a follow-up after the run finishes.",
  },
] as const;

function firstVisit(storage: Storage | undefined) {
  try {
    return storage?.getItem(guideKey) !== "seen";
  } catch {
    return true;
  }
}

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
  const { projects } = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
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
  const [targets, setTargets] = useState(() => {
    const prefs = readPreferences(storage);
    return [0, 1].map((i) =>
      defaultTarget(
        project?.host ?? null,
        project?.id ?? projects.find((p) => p.home && p.host === null)?.id ?? "",
        i,
        prefs,
      ),
    );
  });
  const [index, setIndex] = useState(0);
  const selected = targets[index]!;
  const [page, setPage] = useState<Page>(selection ? "runs" : "team");
  const [prompt, setPrompt] = useState("");
  const [dirty, setDirty] = useState(false);
  const [settingsHost, setSettingsHost] = useState<Host>(selected.hostId);
  const [tour, setTour] = useState(() =>
    openGuide || (!selection && firstVisit(storage)) ? 0 : -1,
  );
  const [approved, setApproved] = useState(false);
  const [runId, setRunId] = useState<string | undefined>(selection?.runId);
  const [launching, setLaunching] = useState(false);
  const [error, setError] = useState("");
  const sending = useRef(false);
  const state = useCatalog(
    shell.preflight,
    page === "accounts" ? settingsHost : selected.hostId,
    storage,
  );
  const runs = useRuns();
  const problems = targets.map((target, i) => {
    const scan = state.scans.get(target.hostId);
    if (scan?.busy) return "Wait for the CLI scan to finish.";
    return (
      issue(target, i, hosts, projects, state.prefs, scan?.inventory) ??
      (i === 0 ? taskIssue(prompt) : undefined)
    );
  });
  const firstProblem = problems.findIndex(Boolean);
  const problem =
    firstProblem >= 0
      ? roleName(firstProblem) + " / " + problems[firstProblem]
      : !prompt.trim()
        ? "Describe the team task to continue."
        : "";
  const hasFallback = targets.some((t) => t.fallbackModels.length > 0);
  const needsConsent = hasFallback && !approved;
  const step = guide[tour];

  function go(next: Page, role = index) {
    setError("");
    setApproved(false);
    if (next === "accounts") setSettingsHost(targets[role]!.hostId);
    setPage(next);
  }

  function showStep(number: number) {
    const next = guide[number];
    if (!next) {
      setTour(-1);
      try {
        storage?.setItem(guideKey, "seen");
      } catch {
        /* Storage can be unavailable. */
      }
      return;
    }
    setTour(number);
    setIndex(next.role);
    go(next.page, next.role);
  }
  function replace(target: OrchestraTarget) {
    // Dropping parent permission must also drop every dependent request.
    setTargets(
      targets.map((current, i) => {
        if (i === index) return target;
        if (index === 0 && current.fullAccess && !target.fullAccess)
          return { ...current, fullAccess: false };
        return current;
      }),
    );
    setDirty(true);
  }
  function add() {
    setTargets([
      ...targets,
      defaultTarget(
        selected.hostId,
        selected.projectId,
        targets.length,
        state.prefs,
        catalog(state.scan?.inventory),
      ),
    ]);
    setIndex(targets.length);
    setDirty(true);
  }
  function remove() {
    setTargets(targets.filter((_, i) => i !== index));
    setIndex(index - 1);
    setDirty(true);
  }

  async function start() {
    if (problem || needsConsent || sending.current) return;
    sending.current = true;
    setLaunching(true);
    setError("");
    try {
      const run = await startOrchestra(planOf(prompt, targets));
      runs.refresh(run);
      setRunId(run.id);
      setDirty(false);
      go("runs");
    } catch (reason) {
      setError(messageOf(reason));
    } finally {
      sending.current = false;
      setLaunching(false);
    }
  }
  const current = runs.runs.filter(active).length;
  const hostCount = new Set(targets.map((t) => t.hostId)).size;
  const footer =
    page === "team" || page === "review" ? (
      <>
        {page === "review" && (
          <Button icon={<ArrowLeft />} disabled={launching} onClick={() => go("team")}>
            Edit team
          </Button>
        )}
        <div className="mr-auto min-w-0 text-muted" aria-live="polite">
          {error ? (
            <p className="orchestra-error" role="alert">
              {error}
            </p>
          ) : firstProblem >= 0 ? (
            <button
              type="button"
              className="text-left underline"
              onClick={() => {
                go("team");
                setIndex(firstProblem);
              }}
            >
              {problem}
            </button>
          ) : (
            problem ||
            targets.length -
              1 +
              (targets.length === 2 ? " worker" : " workers") +
              " on " +
              hostCount +
              (hostCount === 1 ? " host" : " hosts")
          )}
        </div>
        {page === "review" ? (
          <Button
            variant="primary"
            icon={<Play />}
            disabled={!!problem || needsConsent}
            reason={problem || "Approve the fallback models to continue."}
            busy={launching}
            onClick={() => void start()}
          >
            Start run
          </Button>
        ) : (
          <Button
            variant="primary"
            icon={<ArrowRight />}
            disabled={!!problem}
            reason={problem}
            onClick={() => {
              showStep(-1);
              go("review");
            }}
          >
            Review team
          </Button>
        )}
      </>
    ) : undefined;

  return (
    <Dialog
      title="Orchestration Studio"
      size="lg"
      className="orchestra"
      onClose={onClose}
      dirty={dirty && !launching}
      dismissBlocked={launching ? "Waiting for the launch decision." : undefined}
      footer={footer}
    >
      <nav className="orchestra-nav" aria-label="Orchestration">
        <Button
          icon={<TunnelMark />}
          size="sm"
          variant="ghost"
          aria-pressed={page === "team" || page === "review"}
          disabled={launching}
          onClick={() => {
            showStep(-1);
            go("team");
          }}
        >
          Team
        </Button>
        <Button
          icon={<UserMark />}
          size="sm"
          variant="ghost"
          aria-pressed={page === "accounts"}
          disabled={launching}
          onClick={() => {
            showStep(-1);
            go("accounts");
          }}
        >
          CLIs &amp; accounts
        </Button>
        <Button
          icon={<History />}
          size="sm"
          variant="ghost"
          aria-pressed={page === "runs"}
          disabled={launching}
          onClick={() => {
            showStep(-1);
            go("runs");
          }}
        >
          {current ? "Runs (" + current + ")" : "Runs"}
        </Button>
        <Button
          icon={<Info />}
          size="sm"
          className="ml-auto"
          variant="ghost"
          disabled={launching}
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
            <Button
              size="sm"
              data-autofocus
              onClick={() => {
                if (tour === guide.length - 1) {
                  setIndex(0);
                  go("team");
                }
                showStep(tour + 1);
              }}
            >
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
      {page === "team" && (
        <Team
          targets={targets}
          index={index}
          hosts={hosts}
          projects={projects}
          problems={problems}
          state={state}
          prompt={prompt}
          select={setIndex}
          setPrompt={(text) => {
            setPrompt(text);
            setDirty(true);
          }}
          replace={replace}
          add={add}
          remove={remove}
          openSettings={() => {
            showStep(-1);
            go("accounts");
          }}
        />
      )}
      {page === "runs" && (
        <Runs
          initialNode={selection?.runId === runId ? (selection?.node ?? 0) : 0}
          state={runs}
          selected={runId}
          pick={setRunId}
          compose={() => go("team")}
          hosts={hosts}
        />
      )}
      {page === "review" && (
        <section className="orchestra-page tm-scroll-page" aria-label="Review team">
          <h3>Review the run</h3>
          <p className="whitespace-pre-wrap">{prompt}</p>
          <p className="orchestra-hint">
            The parent plans tasks for the workers below and summarizes their replies. Task data and
            results can cross hosts and providers. Each CLI uses its own account and may incur
            charges. Review the native prompt to confirm.
          </p>
          <ol>
            {targets.map((target, i) => {
              const host = hosts.find((h) => h.id === target.hostId);
              const folder = projects.find(
                (p) => p.id === target.projectId && p.host === target.hostId,
              );
              return (
                <li className="orchestra-review" key={roleName(i)}>
                  <strong>
                    {roleName(i)} / {agentName(target)}
                  </strong>
                  <div>
                    <strong>
                      {host?.name}
                      {host?.prod ? " (production)" : ""} / {folder?.name}
                    </strong>
                    <p className="orchestra-path">
                      {folder?.path}
                      {target.worktree ? " (new worktree)" : ""}
                    </p>
                    {i > 0 && !target.task?.trim() && (
                      <p className="text-muted">Parent assigns this task</p>
                    )}
                    {target.executable && <code>{target.executable}</code>}
                    <p>
                      {[target.model || "CLI default", ...target.fallbackModels].join(" → ")}
                      {target.profile ? " / " + target.profile : ""}
                    </p>
                    {target.task && <p className="whitespace-pre-wrap text-muted">{target.task}</p>}
                    {target.fullAccess && (
                      <p className="orchestra-note">
                        Requests full local access. Confirm in the native prompt.
                      </p>
                    )}
                  </div>
                </li>
              );
            })}
          </ol>
          {hasFallback && (
            <Checkbox
              checked={approved}
              disabled={launching}
              onChange={(e) => setApproved(e.currentTarget.checked)}
              label="Allow the parent to retry these workers on the approved fallback models if credit runs out. An existing OpenCode session can carry its history to that provider. Each provider can receive task data and charge its account."
            />
          )}
        </section>
      )}
    </Dialog>
  );
}
