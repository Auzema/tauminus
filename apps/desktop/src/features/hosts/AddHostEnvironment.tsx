// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Add host, steps 3 to 5 (spec 4.4, 4.5), after a try signed in and saved
// the host: Preflight reads the host through the shared inventory, Choose
// environment picks the default shell, and Ready sums up what a terminal
// will meet.

import { type ReactNode, useEffect, useId, useRef, useState } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/Button.tsx";
import {
  AgentMark,
  ArrowLeft,
  CheckCircle,
  Minus,
  Server,
  TerminalMark,
  Warning,
  WarningCircle,
} from "@/design/icons.tsx";
import { Select } from "@/design/Select.tsx";
import type { InventoryView, PromptHandler } from "@/ipc/index.ts";

import {
  type PreflightFacts,
  addedMessage,
  agentsSummary,
  canBeReady,
  described,
  firstShell,
  homeProjectName,
  hostProject,
  readPreflight,
  shellToSave,
} from "./add-host-environment.ts";
import { messageOf } from "./hosts-store.ts";
import "./add-host.css";

type EnvironmentStep = "preflight" | "environment" | "ready";

/** The host the try saved. */
export interface AddedHost {
  id: string;
  label: string;
  /** `user@host:port` as it signed in. */
  target: string;
  /** SSH questions when opening the saved host, cancelled when this wizard try ends. */
  onPrompt: PromptHandler;
}

interface Options {
  shell: Workbench;
  /** `undefined` until a try signed in and saved the host: the steps wait. */
  host: AddedHost | undefined;
  /** Back from Preflight: to Connection, every entry kept. */
  onBack: () => void;
  /** The host is open in a terminal; the dialog may close. */
  onDone: () => void;
}

interface EnvironmentView {
  step: EnvironmentStep;
  body: ReactNode;
  footer: ReactNode;
  back: () => void;
  backBlocked: string | undefined;
  /** The step on screen stopped at a failure. */
  failed: boolean;
}

const plural = (n: number, word: string) => `${n} ${word}${n === 1 ? "" : "s"}`;

/**
 * Steps 3 to 5 for `host`. Preflight runs once as they open and again only
 * on Retry; each run has a number, and one that is no
 * longer the latest, or ends after the dialog closed, changes nothing.
 */
export function useEnvironmentSteps({
  shell,
  host,
  onBack,
  onDone,
}: Options): EnvironmentView | undefined {
  const preflight = shell.preflight;
  const [step, setStep] = useState<EnvironmentStep>("preflight");
  const [inventory, setInventory] = useState<InventoryView>();
  const [chosenShell, setChosenShell] = useState<string>();
  const [confirmed, setConfirmed] = useState<string>();
  const [failure, setFailure] = useState<string>();
  const [openError, setOpenError] = useState<string>();
  const [busy, setBusy] = useState<string>();
  const shellHintId = useId();
  const facts = inventory ? readPreflight(inventory) : undefined;

  const runs = useRef(0);
  const alive = useRef(true);
  useEffect(() => {
    alive.current = true;
    return () => {
      alive.current = false;
    };
  }, []);

  /** Runs preflight; the facts, or `undefined` when it could not run or is stale. */
  const check = async (): Promise<{ view: InventoryView; facts: PreflightFacts } | undefined> => {
    if (!preflight || !host) return undefined;
    const mine = ++runs.current;
    setBusy(`Running preflight on ${host.label}…`);
    setFailure(undefined);
    try {
      const view = await preflight.run(host.id);
      if (mine !== runs.current || !alive.current) return undefined;
      setInventory(view);
      return { view, facts: readPreflight(view) };
    } catch (error) {
      if (mine !== runs.current || !alive.current) return undefined;
      setStep("preflight");
      setFailure(`Preflight could not run: ${messageOf(error)}`);
      return undefined;
    } finally {
      if (mine === runs.current && alive.current) setBusy(undefined);
    }
  };

  /** Preflight, then Choose environment when every check passed (4.4-R8). */
  const runPreflight = async () => {
    const done = await check();
    if (!done) return;
    if (done.facts.failed.length > 0) {
      setStep("preflight");
      setFailure(`${plural(done.facts.failed.length, "preflight check")} failed`);
      return;
    }
    // A retry keeps what the user chose, while the check still finds it.
    setChosenShell((now) => firstShell(done.facts, now ?? done.view.defaultShell));
    setStep("environment");
  };

  /** Stores the shell when it changed, then shows Ready. */
  const finish = async (view: InventoryView, shellPath: string) => {
    if (!host) return;
    setFailure(undefined);
    const toSave = shellToSave(view, shellPath);
    if (toSave !== undefined && preflight) {
      setBusy(`Saving the default shell of ${host.label}…`);
      try {
        const saved = await preflight.setDefaultShell(host.id, toSave);
        if (!alive.current) return;
        setInventory(saved);
      } catch (error) {
        if (!alive.current) return;
        setFailure(`The default shell was not saved: ${messageOf(error)}`);
        return;
      } finally {
        if (alive.current) setBusy(undefined);
      }
    }
    setConfirmed(shellPath);
    setStep("ready");
  };

  const open = async () => {
    if (!host || !confirmed) return;
    setOpenError(undefined);
    setBusy(`Opening ${host.label}…`);
    try {
      let project = hostProject(shell.projects.getSnapshot().projects, host.id);
      if (!project) {
        // Preflight released its connection. Browsing and adding a remote folder need a live one.
        await shell.projects.connect(host.id, host.onPrompt);
        if (!alive.current) return;
        const home = await shell.projects.browse(host.id, null);
        if (!alive.current) return;
        project = (
          await shell.projects.add({
            host: host.id,
            path: home.path,
            name: homeProjectName(host.label),
          })
        ).added;
      }
      if (!alive.current) return;
      const opened = shell.tabs.newTerminalIn(project);
      if (!opened.ok) {
        setOpenError(opened.reason);
        return;
      }
      shell.toast(addedMessage(host.label, confirmed));
      onDone();
    } catch (error) {
      if (alive.current) setOpenError(`Could not open ${host.label}: ${messageOf(error)}`);
    } finally {
      if (alive.current) setBusy(undefined);
    }
  };

  // Preflight runs as the steps open for a host: again after Back and a new try.
  const startedFor = useRef<AddedHost>(undefined);
  useEffect(() => {
    if (!host || startedFor.current === host) return;
    startedFor.current = host;
    void runPreflight();
  });

  /** Back to Connection: what the steps found goes, and a run under way changes nothing. */
  const leave = () => {
    runs.current += 1;
    setConfirmed(undefined);
    setStep("preflight");
    setInventory(undefined);
    setFailure(undefined);
    setOpenError(undefined);
    setBusy(undefined);
    onBack();
  };

  if (!host) return undefined;
  const state = {
    accepted: true,
    ...(facts && { facts }),
    ...(chosenShell && { shell: chosenShell }),
    ...(failure !== undefined && { failure }),
  };
  const ready = canBeReady(state);

  const back = () => {
    if (step === "preflight") leave();
    else if (step === "environment") {
      setFailure(undefined);
      setStep("preflight");
    } else {
      setOpenError(undefined);
      setStep("environment");
    }
  };
  let body: ReactNode;
  let footer: ReactNode;
  if (step === "preflight") {
    body = (
      <>
        {failure && <Failure title={failure} />}
        {busy ? (
          <p className="m-0 text-sm text-muted">{busy}</p>
        ) : facts ? (
          <PreflightList facts={facts} />
        ) : preflight ? null : (
          <p className="text-sm text-muted">Preflight is not available in this build.</p>
        )}
      </>
    );
    // Back from Choose environment on a clean check goes on without probing the host again.
    const clean =
      busy === undefined &&
      failure === undefined &&
      facts !== undefined &&
      facts.failed.length === 0;
    footer = (
      <>
        <Button
          disabled={busy !== undefined}
          reason="Preflight is running"
          variant="ghost"
          icon={<ArrowLeft />}
          className="tm-step-back"
          onClick={back}
        >
          Back
        </Button>
        <Button
          variant={clean ? "secondary" : "primary"}
          {...(!clean && { "data-autofocus": true })}
          busy={busy !== undefined}
          disabled={busy !== undefined || !preflight}
          reason={preflight ? "Preflight is running" : "Preflight is not available in this build"}
          onClick={() => void runPreflight()}
        >
          Retry preflight
        </Button>
        {clean && (
          <Button variant="primary" data-autofocus onClick={() => setStep("environment")}>
            Continue
          </Button>
        )}
      </>
    );
  } else if (step === "environment" && facts && inventory) {
    body = (
      <>
        <PreflightList
          facts={facts}
          extra={[
            {
              icon: <TerminalMark />,
              term: "Default shell",
              tone: "stacked",
              value: (
                <>
                  <Select
                    aria-label="Default shell"
                    aria-describedby={shellHintId}
                    value={chosenShell}
                    disabled={busy !== undefined}
                    placeholder="Choose a shell"
                    options={facts.shells.map((s) => ({
                      value: s.path,
                      label: `${described(s)} (${s.path})`,
                    }))}
                    onChange={(path) => {
                      setChosenShell(path);
                      setFailure(undefined);
                    }}
                  />
                  <p id={shellHintId} className="mt-1.5 mb-0 text-xs text-muted">
                    {facts.login
                      ? `Login shell on ${host.label}: ${facts.login.path}. New terminals start the shell chosen here; open ones keep theirs.`
                      : "New terminals start the shell chosen here; open ones keep theirs."}
                  </p>
                </>
              ),
            },
          ]}
        />
        {busy && <p className="mt-3 mb-0 text-sm text-muted">{busy}</p>}
        {failure && (
          <div className="mt-3">
            <Failure title={failure} />
          </div>
        )}
      </>
    );
    const blocked =
      busy !== undefined ? busy : chosenShell === undefined ? "Choose a default shell" : undefined;
    footer = (
      <>
        <Button
          disabled={busy !== undefined}
          reason={busy ?? ""}
          variant="ghost"
          icon={<ArrowLeft />}
          className="tm-step-back"
          onClick={back}
        >
          Back
        </Button>
        <Button
          variant="primary"
          data-autofocus
          disabled={blocked !== undefined}
          {...(blocked !== undefined && { reason: blocked })}
          busy={busy !== undefined}
          onClick={() => {
            if (chosenShell !== undefined) void finish(inventory, chosenShell);
          }}
        >
          {preflight &&
          chosenShell !== undefined &&
          shellToSave(inventory, chosenShell) !== undefined
            ? "Save and review"
            : "Review"}
        </Button>
      </>
    );
  } else {
    body =
      ready && facts && confirmed ? (
        <>
          <FactRows
            rows={[
              {
                icon: <Server />,
                term: "Target",
                value: <span className="font-mono">{host.target}</span>,
              },
              {
                icon: <TerminalMark />,
                term: "Default shell",
                value: <span className="font-mono">{confirmed}</span>,
              },
              { icon: <AgentMark />, term: "Agents", value: agentsSummary(facts) },
            ]}
          />
          {busy && <p className="m-0 text-sm text-muted">{busy}</p>}
          {openError && <Failure title={openError} />}
        </>
      ) : (
        <Failure title="Not ready: a check failed. Go back to fix it." />
      );
    footer = (
      <>
        <Button
          disabled={busy !== undefined}
          reason={busy ?? ""}
          variant="ghost"
          icon={<ArrowLeft />}
          className="tm-step-back"
          onClick={back}
        >
          Back
        </Button>
        <Button
          variant="primary"
          data-autofocus
          disabled={!ready || busy !== undefined}
          reason={busy ?? "A check failed"}
          busy={busy !== undefined}
          onClick={() => void open()}
        >
          {`Open ${host.label}`}
        </Button>
      </>
    );
  }

  return {
    step,
    back,
    backBlocked: busy,
    body: (
      <>
        {body}
        {/* Mounted before its text changes, so each busy line is read out. */}
        <output className="sr-only">{busy ?? ""}</output>
      </>
    ),
    footer,
    failed: (step !== "ready" && failure !== undefined) || (step === "ready" && !ready),
  };
}

function Failure({ title }: { title: string }) {
  return (
    <div
      role="alert"
      className="mb-3 flex gap-2 rounded-md border border-danger-line bg-danger-bg px-3 py-2 text-sm"
    >
      <Warning className="mt-0.5 size-4 shrink-0 text-danger" aria-hidden />
      <p className="m-0 min-w-0 break-words">{title}</p>
    </div>
  );
}

/**
 * What preflight found, one row per kind. A check that could not run on this
 * host names why, and a failed check names its reason.
 */
function PreflightList({
  facts,
  extra = NO_ROWS,
}: {
  facts: PreflightFacts;
  /** Rows to add after the facts, such as the default shell's picker. */
  extra?: readonly FactRow[];
}) {
  const shells = facts.shells
    .map((s) => (s.name === facts.login?.name ? `${s.name} (login)` : s.name))
    .join(", ");
  const rows: FactRow[] = [];
  if (facts.os)
    rows.push({ icon: <CheckCircle className="text-ok" />, term: "System", value: facts.os });
  if (facts.shells.length > 0)
    rows.push({ icon: <CheckCircle className="text-ok" />, term: "Shells", value: shells });
  if (facts.agents.length > 0)
    rows.push({
      icon: <CheckCircle className="text-ok" />,
      term: "Agent CLIs",
      value: facts.agents.map((a) => `${a.name}${a.version ? ` ${a.version}` : ""}`).join(", "),
    });
  for (const u of facts.unsupported)
    rows.push({
      id: `unsupported:${u.check}`,
      icon: <Minus />,
      term: u.check,
      value: `Not supported here: ${u.reason}`,
      tone: "muted",
    });
  for (const f of facts.failed)
    rows.push({
      id: `failed:${f.check}`,
      icon: <WarningCircle className="text-danger" />,
      term: f.check,
      value: `Check failed: ${f.reason}`,
      tone: "danger",
    });
  rows.push(...extra);
  return <FactRows label="Preflight results" rows={rows} />;
}

const NO_ROWS: readonly FactRow[] = [];

interface FactRow {
  /** Unique among the rows; the term when omitted. */
  id?: string;
  icon: ReactNode;
  term: string;
  value: ReactNode;
  /** `muted` for a check that could not run here, `stacked` for a value over several lines. */
  tone?: "danger" | "muted" | "stacked";
}

/** Facts as quiet rows: a mark, a name and its value, without rules between them. */
function FactRows({ rows, label }: { rows: readonly FactRow[]; label?: string }) {
  return (
    <dl className="add-host-facts" {...(label && { "aria-label": label })}>
      {rows.map((row) => (
        <div key={row.id ?? row.term} data-tone={row.tone}>
          <dt>
            <span aria-hidden="true">{row.icon}</span>
            {row.term}
          </dt>
          <dd>{row.value}</dd>
        </div>
      ))}
    </dl>
  );
}
