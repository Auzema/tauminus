// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Builds the Session info view model and spec-10 survival rows for a tab
// (spec 6.4, 10, 25.3). Pure: no React and no Tauri.

import type { TerminalStatus } from "@/features/terminal/controller.ts";
import type { ProjectView, SessionSpec } from "@/ipc/index.ts";

import type { PaneId } from "./layout.ts";
import { LIFECYCLE_LABEL, tabLifecycleOf, tabOriginOf } from "./origin.ts";

type SurvivalKind = "kept" | "plain-local" | "plain-ssh";

interface SurvivalRow {
  readonly event: string;
  readonly outcome: string;
}

const SURVIVAL_TABLE: Record<SurvivalKind, readonly SurvivalRow[]> = {
  kept: [
    { event: "Network lost", outcome: "Goes on" },
    { event: "Quit the app", outcome: "Goes on, unless you end it" },
    { event: "Host reboot", outcome: "Process lost" },
  ],
  "plain-local": [
    { event: "Network lost", outcome: "Unaffected" },
    { event: "Quit the app", outcome: "Process lost" },
    { event: "Host reboot", outcome: "Process lost" },
  ],
  "plain-ssh": [
    { event: "Network lost", outcome: "Connection lost; remote process unverified" },
    { event: "Quit the app", outcome: "Connection closed; remote process unverified" },
    { event: "Host reboot", outcome: "Process lost" },
  ],
};

/**
 * What disconnect, quit and host reboot do to a session of `kind`, matching
 * the survival table in spec section 10. O(1).
 */
export function survivalRows(kind: SurvivalKind): readonly SurvivalRow[] {
  return SURVIVAL_TABLE[kind];
}

/** A pane's state in words. `local` for one on this computer. O(1). */
export function statusText(status: TerminalStatus, local = false): string {
  switch (status.kind) {
    case "starting":
      return "Starting";
    case "running":
      return "Running";
    case "exited":
      return status.code === null ? "Ended" : `Ended with code ${status.code}`;
    case "cached":
      return "Cached";
    case "away":
      return local ? "Not answering" : "Running, host out of reach";
    case "failed":
    default:
      return `Failed: ${status.message}`;
  }
}

export interface SessionPaneInput {
  readonly id: PaneId;
  readonly label: string;
  readonly spec: SessionSpec | undefined;
  readonly status: TerminalStatus | undefined;
  /** It goes on without the app (ADR 0053). */
  readonly outlivesApp?: boolean | undefined;
  readonly cwd?: string | undefined;
}

interface SessionInfoInput {
  readonly tabName: string;
  readonly hostId: string | null;
  readonly hostLabel: string;
  readonly project: ProjectView | undefined;
  readonly projectId: string | null;
  readonly panes: readonly SessionPaneInput[];
  readonly focusedPaneId?: PaneId | undefined;
}

interface SessionPaneInfo {
  readonly id: PaneId;
  readonly number: number;
  readonly label: string;
  readonly status: string;
  readonly cwd: string;
}

interface SessionInfoModel {
  readonly title: string;
  readonly host: string;
  readonly project: string;
  readonly projectOrigin: string | undefined;
  readonly tabOrigin: string | undefined;
  readonly runtime: string;
  readonly lifecycle: string | undefined;
  readonly panes: readonly SessionPaneInfo[];
  readonly survival: readonly SurvivalRow[];
}

function nonEmpty(value: string | null | undefined): string | undefined {
  const trimmed = value?.trim();
  return trimmed ? trimmed : undefined;
}

function isLocal(spec: SessionSpec | undefined): boolean {
  return spec?.kind === "local" || (spec?.kind === "plain-agent" && spec.hostId === null);
}

function runtimeClassification(primarySpec: SessionSpec | undefined): {
  runtime: string;
  survivalKind: SurvivalKind | undefined;
} {
  switch (primarySpec?.kind) {
    case undefined:
    case "local":
      return { runtime: "Plain local terminal", survivalKind: "plain-local" };
    case "host":
      return { runtime: "Plain SSH", survivalKind: "plain-ssh" };
    case "telnet":
      return { runtime: "Telnet", survivalKind: "plain-ssh" };
    case "mosh":
      return { runtime: "Mosh", survivalKind: "plain-ssh" };
    case "serial":
      return { runtime: "Serial port", survivalKind: "plain-local" };
    case "plain-agent":
      return primarySpec.hostId === null
        ? { runtime: "Foreground terminal", survivalKind: "plain-local" }
        : { runtime: "Foreground terminal over SSH", survivalKind: "plain-ssh" };
    case "unavailable":
    default:
      return { runtime: "Unavailable", survivalKind: undefined };
  }
}

/**
 * Turns a tab's placement and panes into the view model that
 * SessionInfoDialog renders. O(P) for P panes.
 */
export function buildSessionInfo(input: SessionInfoInput): SessionInfoModel {
  const specs = input.panes.map((p) => p.spec);
  const focused =
    input.focusedPaneId === undefined
      ? undefined
      : input.panes.find((p) => p.id === input.focusedPaneId && p.spec !== undefined);
  const primary = focused ?? input.panes.find((p) => p.spec !== undefined);
  const primarySpec = primary?.spec;

  const projectLabel = input.project
    ? input.project.path
      ? `${input.project.name} (${input.project.path})`
      : input.project.name
    : input.projectId === null
      ? "No project"
      : "Missing project";
  const projectOrigin = input.project
    ? "Added manually"
    : input.projectId !== null
      ? "Unknown"
      : undefined;

  const { runtime, survivalKind: plain } = runtimeClassification(primarySpec);
  const survivalKind = plain && primary?.outlivesApp ? "kept" : plain;
  // Kept on a host, it does not end with the connection.
  const lifecycle = survivalKind === "kept" ? "process" : tabLifecycleOf(specs);

  return {
    title: input.tabName,
    host: input.hostLabel,
    project: projectLabel,
    projectOrigin,
    tabOrigin: tabOriginOf(specs, input.hostId)?.label,
    runtime,
    lifecycle: lifecycle && LIFECYCLE_LABEL[lifecycle],
    panes: input.panes.map((pane, index) => ({
      id: pane.id,
      number: index + 1,
      label: pane.label,
      status: pane.status ? statusText(pane.status, isLocal(pane.spec)) : "Closed",
      cwd: nonEmpty(pane.cwd) ?? "Not reported",
    })),
    survival: survivalKind ? survivalRows(survivalKind) : [],
  };
}
