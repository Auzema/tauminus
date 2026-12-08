// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState, useSyncExternalStore } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import type { HostView } from "@/ipc/index.ts";

import type { HostImpact } from "./host-impact.ts";
import { messageOf } from "./hosts-store.ts";

const noSubscribe = () => () => {};

function plural(count: number, noun: string): string {
  return `${count} ${noun}${count === 1 ? "" : "s"}`;
}

/** What each kind of open work on the host is, with its names. */
function rows(impact: HostImpact): readonly { kind: string; names: readonly string[] }[] {
  return [
    { kind: plural(impact.sessions.length, "session"), names: impact.sessions },
    { kind: plural(impact.tabs.length, "tab"), names: impact.tabs },
    { kind: plural(impact.tunnels.length, "active tunnel"), names: impact.tunnels },
    { kind: plural(impact.transfers.length, "transfer"), names: impact.transfers },
  ].filter((row) => row.names.length > 0);
}

/** The sentences that say what each button leaves and what it ends. */
function notes(impact: HostImpact, host: string): readonly string[] {
  const lines: string[] = [];
  if (impact.kept.length > 0) {
    const names = impact.kept.join(" and ");
    lines.push(`Detach keeps the ${names} sessions running on ${host}. End stops them.`);
  }
  if (impact.ending > 0) {
    lines.push(
      `Plain SSH sessions end when their panes close, and the remote process is unverified: Tauminus does not check what is left on ${host} afterwards.`,
    );
  }
  if (impact.tunnels.length > 0 || impact.transfers.length > 0) {
    lines.push("Tunnels stop and transfers are cancelled either way.");
  }
  if (impact.tabs.length > 0) lines.push(`The host's tabs close.`);
  return lines;
}

/**
 * The question before a saved host is deleted (spec 4.1-R6, 25.3). It lists
 * what is open on the host, by count and name, and asks: detach, so the
 * host's tmux and Herdr sessions keep running; end them; or cancel. Nothing
 * on the host's machine is deleted. Cancel has the focus and End them is the
 * danger button.
 */
export function DeleteHostDialog({ shell, host }: { shell: Workbench; host: HostView }) {
  // Re-read as tabs, tunnels and transfers come and go while it is open.
  useSyncExternalStore(shell.workspace.subscribe, shell.workspace.getSnapshot);
  useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getSnapshot);
  useSyncExternalStore(shell.forwards?.subscribe ?? noSubscribe, () =>
    shell.forwards?.getSnapshot(),
  );
  const { quitTransfers } = useSyncExternalStore(shell.subscribe, shell.getState);
  useEffect(() => shell.windowLifecycle.watchQuitImpact(), [shell]);

  const impact = shell.hostActions.hostImpact(host.id, quitTransfers);
  const [pending, setPending] = useState<"detach" | "end">();
  const [error, setError] = useState<string>();
  const cancel = () => {
    if (!pending) shell.hostActions.cancelDeleteHost();
  };
  const run = async (how: "detach" | "end") => {
    setPending(how);
    setError(undefined);
    try {
      await shell.hostActions.deleteHost(host.id, how);
    } catch (failure) {
      setError(messageOf(failure));
      setPending(undefined);
    }
  };
  const checking = impact.transfersStatus === "loading";
  const runtime = impact.kept.length > 0;
  const lines = notes(impact, host.label);
  return (
    <Dialog
      size="sm"
      destructive
      title={`Delete ${host.label} from Tauminus?`}
      description="Nothing on the host is deleted."
      onClose={cancel}
      footer={
        <>
          <Button data-autofocus disabled={pending !== undefined} onClick={cancel}>
            Cancel
          </Button>
          {impact.open ? (
            <>
              <Button
                variant="danger"
                disabled={pending !== undefined || checking}
                onClick={() => void run("end")}
              >
                {pending === "end" ? "Ending…" : "End them"}
              </Button>
              <Button
                variant="primary"
                disabled={pending !== undefined || checking}
                onClick={() => void run("detach")}
              >
                {pending === "detach"
                  ? "Detaching…"
                  : runtime
                    ? "Detach and keep running"
                    : "Detach"}
              </Button>
            </>
          ) : (
            <Button
              variant="danger"
              disabled={pending !== undefined || checking}
              onClick={() => void run("detach")}
            >
              {pending === undefined ? "Delete host" : "Deleting…"}
            </Button>
          )}
        </>
      }
    >
      {impact.open ? (
        <ul className="space-y-1" aria-label={`Open on ${host.label}`}>
          {rows(impact).map((row) => (
            <li key={row.kind} className="flex gap-2">
              <span>{row.kind}</span>
              <span className="min-w-0 truncate text-muted">{row.names.join(", ")}</span>
            </li>
          ))}
        </ul>
      ) : (
        <p>{`No open sessions, tabs, tunnels or transfers on ${host.label}.`}</p>
      )}
      {checking && <p className="text-muted">Checking active transfers…</p>}
      {impact.transfersError !== undefined && (
        <output className="block">
          Could not check active transfers: {impact.transfersError}. Deleting the host still cancels
          them.
        </output>
      )}
      {lines.map((line) => (
        <p key={line} className="text-muted">
          {line}
        </p>
      ))}
      {error && (
        <p role="alert" className="text-error">
          {error}
        </p>
      )}
    </Dialog>
  );
}

/**
 * The delete question, for as long as one is open and its host is saved. It
 * closes by itself when the host leaves the list, deleted here or elsewhere.
 */
export function DeleteHostQuestion({ shell }: { shell: Workbench }) {
  const { view } = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const { deletingHost } = useSyncExternalStore(shell.subscribe, shell.getState);
  const host = view.hosts.find((item) => item.id === deletingHost);
  return host ? <DeleteHostDialog key={host.id} shell={shell} host={host} /> : null;
}
