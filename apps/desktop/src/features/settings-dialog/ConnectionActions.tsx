// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useRef, useState } from "react";

import { environmentSummary } from "@/app/preflight-summary.ts";
import { Button } from "@/design/index.ts";
import type { PreflightClient } from "@/ipc/index.ts";

/** Why a button waits, shown as its reason. */
const NO_CHECK = "Environment checks are unavailable in this window";
const NO_TOOLS = "Host tools are unavailable in this window";

const message = (error: unknown): string =>
  error instanceof Error ? error.message : String(error);

/**
 * What the Connections group offers for the host in Host scope: run its
 * preflight again, and open it in Host tools. Both are explicit actions;
 * nothing here runs by itself. A result belongs to the host it ran for: one
 * that arrives after the scope moved to another host is dropped.
 */
export function ConnectionActions({
  host,
  label,
  preflight,
  checkReason,
  onOpenHostTools,
}: {
  host: string;
  label: string;
  preflight: PreflightClient | undefined;
  /** Why Run preflight again cannot run for this host; `undefined` when it can. */
  checkReason: string | undefined;
  onOpenHostTools: ((host: string) => void) | undefined;
}) {
  // The newest run, for the host it ran on. A reply of an older run is dropped, so
  // the text on screen is always the answer to the last Run preflight again.
  const [state, setState] = useState<{
    host: string;
    phase: "running" | "done" | "failed";
    text: string;
  }>();
  const latest = useRef(0);
  const shown = state?.host === host ? state : undefined;
  const running = shown?.phase === "running";

  const run = () => {
    if (!preflight || checkReason !== undefined || running) return;
    const mine = ++latest.current;
    setState({ host, phase: "running", text: "" });
    preflight.run(host).then(
      (inventory) => {
        if (latest.current !== mine) return;
        // A probe that failed or is unsupported is a problem to read, not a result.
        const problem = inventory.probes.some(
          (p) => p.status === "failed" || p.status === "unsupported",
        );
        const text = environmentSummary(label, inventory.probes);
        setState({ host, phase: problem ? "failed" : "done", text });
      },
      (error: unknown) => {
        if (latest.current !== mine) return;
        setState({ host, phase: "failed", text: `Check failed. ${message(error)}` });
      },
    );
  };

  return (
    <div className="tm-set-connection-actions">
      <div className="tm-set-row">
        <div className="tm-set-text">
          <span className="tm-set-label">Preflight on {label}</span>
          <p className="tm-set-desc">
            Checks the system, shells, agent CLIs, tmux and Herdr on {label} again. Nothing runs
            there until you choose it.
          </p>
        </div>
        <div className="tm-set-ctl">
          <Button
            size="sm"
            busy={running}
            disabled={!preflight || checkReason !== undefined || running}
            {...(checkReason !== undefined
              ? { reason: checkReason }
              : !preflight
                ? { reason: NO_CHECK }
                : {})}
            onClick={run}
          >
            Run preflight again
          </Button>
        </div>
      </div>
      {shown?.phase === "failed" ? (
        <p className="tm-set-error" role="alert">
          {shown.text}
        </p>
      ) : null}
      {shown?.phase === "done" ? <output className="tm-set-desc">{shown.text}</output> : null}
      <div className="tm-set-row">
        <div className="tm-set-text">
          <span className="tm-set-label">Host details</span>
          <p className="tm-set-desc">
            Address, login, route, character set and the rest of {label} are edited in Host tools.
          </p>
        </div>
        <div className="tm-set-ctl">
          <Button
            size="sm"
            disabled={!onOpenHostTools}
            {...(!onOpenHostTools ? { reason: NO_TOOLS } : {})}
            onClick={() => onOpenHostTools?.(host)}
          >
            Open in Host tools
          </Button>
        </div>
      </div>
    </div>
  );
}
