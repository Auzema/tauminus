// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { Button } from "@/design/index.ts";
import {
  Cancelled,
  CheckCircle,
  NotInstalled,
  Offline,
  Refresh,
  UpdateAvailable,
} from "@/design/icons.tsx";
import { isBusy } from "@/features/settings-dialog/write.ts";
import type { HostChoice } from "@/features/settings-dialog/SettingsDialog.tsx";
import type { HostDependenciesClient, HostDependencyView } from "@/ipc/index.ts";

const labels: Record<string, string> = {
  claude: "Claude Code",
  codex: "Codex",
  opencode: "OpenCode",
  gemini: "Gemini CLI",
};
const states: Record<HostDependencyView["status"], string> = {
  notChecked: "Not checked",
  notInstalled: "Not installed",
  installed: "Installed",
  upToDate: "Up to date",
  updateAvailable: "Update available",
  unsupported: "Unsupported",
  checkFailed: "Check failed",
};

/** Each state's mark, as the reference draws them. */
const marks: Record<HostDependencyView["status"], ReactNode> = {
  notChecked: <NotInstalled aria-hidden="true" />,
  notInstalled: <NotInstalled aria-hidden="true" />,
  installed: <CheckCircle aria-hidden="true" />,
  upToDate: <CheckCircle aria-hidden="true" />,
  updateAvailable: <UpdateAvailable aria-hidden="true" />,
  unsupported: <Cancelled aria-hidden="true" />,
  checkFailed: <Offline aria-hidden="true" />,
};

/**
 * One line of facts, as the reference writes it: "Installed 3.4, available 3.5.
 * npm". Facts nobody has read, or that the state already
 * says, are left out. The check time shows only when it differs from the
 * section's (`checked`). The versions keep their own element.
 */
function facts(row: HostDependencyView, checked: number | null): ReactNode {
  const parts: ReactNode[] = [];
  const available =
    row.availableVersion && row.availableVersion !== row.version
      ? `, available ${row.availableVersion}`
      : "";
  // The state already says Installed; the line then names only the version.
  if (row.version) {
    parts.push(
      <span key="v">
        {row.status === "installed" ? "Version" : "Installed"} <span>{row.version}</span>
        {available}
      </span>,
    );
  } else if (found.has(row.status)) {
    // Found, but its version could not be read. Rows where nothing was found say nothing.
    parts.push(<span key="v">Version unknown{available}</span>);
  }
  if (row.source) parts.push(row.source);
  if (
    row.checkedMs !== null &&
    (checked === null || checkedAt(row.checkedMs) !== checkedAt(checked))
  ) {
    parts.push(`Checked ${checkedAt(row.checkedMs)}`);
  }
  return parts.flatMap((part, i) => (i === 0 ? [part] : [". ", part]));
}

/** "13:50" today, the date otherwise, as the reference keeps it short. */
function checkedAt(ms: number): string {
  const at = new Date(ms);
  return at.toDateString() === new Date().toDateString()
    ? at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })
    : at.toLocaleDateString();
}

/** States that mean the executable was found on the host. */
const found = new Set<HostDependencyView["status"]>(["installed", "upToDate", "updateAvailable"]);

type Checked = ReturnType<HostDependenciesClient["check"]>;
const pendingChecks = new WeakMap<HostDependenciesClient, Map<string, Checked>>();

interface Props {
  client: HostDependenciesClient;
  hosts: readonly HostChoice[];
  scope?: string | undefined;
}

const local = { id: null, name: "This computer", online: true, ssh: true, endpoint: "" } as const;

export function HostDependenciesSection({ client, hosts, scope }: Props) {
  const host = scope === undefined ? local : hosts.find((h) => h.id === scope);
  return (
    <section className="tm-set-upd-section" aria-label="Host dependencies">
      {!host && <p className="tm-set-note">Host unavailable</p>}
      {host &&
        (host.ssh === false ? (
          <p className="tm-set-note">Dependency checks require an SSH host or This computer.</p>
        ) : (
          <HostInventory
            key={JSON.stringify([host.id, host.endpoint])}
            client={client}
            host={host.id}
            endpoint={host.endpoint ?? ""}
            name={host.name}
            online={host.online === true}
          />
        ))}
    </section>
  );
}

function HostInventory({
  client,
  host,
  endpoint,
  name,
  online,
}: Pick<Props, "client"> & {
  host: string | null;
  endpoint: string;
  name: string;
  online: boolean;
}) {
  const [rows, setRows] = useState<HostDependencyView[]>([]);
  const [checking, setChecking] = useState(false);
  const [error, setError] = useState<string>();
  const [checkFailed, setCheckFailed] = useState(false);
  const current = useRef<object>(undefined);
  const alive = useRef(false);
  const read = useCallback(
    (check: boolean) => {
      if (!alive.current) return;
      const mine = {};
      current.current = mine;
      const key = JSON.stringify([host, endpoint]);
      const group = pendingChecks.get(client) ?? new Map<string, Checked>();
      let checkingHost = group.get(key);
      if (check && !checkingHost) {
        checkingHost = client.check(host);
        group.set(key, checkingHost);
        pendingChecks.set(client, group);
        const release = () => group.delete(key);
        void checkingHost.then(release, release);
      }
      setChecking(checkingHost !== undefined);
      setError(undefined);
      // Reopening a host waits for its existing check. Keep its saved rows visible meanwhile.
      if (!check && checkingHost) {
        void client.get(host).then(
          (view) => {
            if (current.current === mine && group.has(key)) setRows(view.rows);
          },
          () => undefined,
        );
      }
      const job = checkingHost ?? client.get(host);
      void job
        .then(
          (view) => {
            if (current.current !== mine) return;
            setRows(view.rows);
            setCheckFailed(false);
          },
          (cause: unknown) => {
            if (current.current !== mine) return;
            const busy = checkingHost !== undefined && isBusy(cause);
            setError(cause instanceof Error ? cause.message : String(cause));
            setCheckFailed(checkingHost !== undefined && !busy);
            if (checkingHost) {
              // The failed check may have overtaken the initial read of the saved inventory.
              void client.get(host).then(
                (saved) => {
                  if (current.current === mine) setRows(saved.rows);
                },
                () => undefined,
              );
            }
          },
        )
        .finally(() => {
          if (current.current === mine) setChecking(false);
        });
    },
    [client, host, endpoint],
  );

  useEffect(() => {
    alive.current = true;
    read(false);
    return () => {
      alive.current = false;
      current.current = undefined;
    };
  }, [read]);

  const blocked = !online
    ? "Host is offline"
    : checking
      ? "A dependency check is running"
      : undefined;
  // The newest check of this host, said once beside its button.
  const times = rows.flatMap((row) => (row.checkedMs === null ? [] : [row.checkedMs]));
  const checked = times.length > 0 ? Math.max(...times) : null;
  const unchecked = rows.length > 0 && rows.every((r) => r.status === "notChecked");
  const renderRow = (row: HostDependencyView) => (
    <DependencyRow
      key={row.id}
      sharedState={unchecked && !checkFailed}
      row={row}
      checked={checked}
      checkFailed={checkFailed}
    />
  );
  return (
    <>
      <div className="tm-set-subhead">
        <h3 className="tm-set-gh">
          {host === null ? "Dependencies · This computer" : "Dependencies"}
        </h3>
        <span className="tm-set-inline-label flex-wrap">
          {checked !== null && !checking ? <span>Checked {checkedAt(checked)}</span> : null}
          {online && checked === null && unchecked && !checking && !checkFailed ? (
            <span>Not checked</span>
          ) : null}
          <Button
            icon={<Refresh />}
            size="sm"
            busy={checking}
            disabled={checking || !online}
            {...(blocked ? { reason: blocked } : {})}
            onClick={() => read(true)}
          >
            {checking ? "Checking…" : "Check dependencies"}
          </Button>
        </span>
      </div>
      {!online ? (
        <p className="tm-set-note">
          {checked === null
            ? "Connect to " + name + " to check installed agent CLIs."
            : "Host is offline"}
        </p>
      ) : null}
      {error ? (
        <p role="alert">
          {checkFailed ? "Check failed. " : ""}
          {error}
        </p>
      ) : null}
      {rows.length > 0 && (
        <>
          <h3 className="tm-set-gh">Agent CLIs</h3>
          <div className="tm-deps">{rows.map(renderRow)}</div>
        </>
      )}
    </>
  );
}

/** One dependency on one line, its actions at the right, as the reference lists them. */
function DependencyRow({
  sharedState,
  row,
  checked,
  checkFailed,
}: {
  sharedState: boolean;
  row: HostDependencyView;
  checked: number | null;
  checkFailed: boolean;
}) {
  const [how, setHow] = useState(false);
  const status = checkFailed ? "checkFailed" : row.status;
  const label = labels[row.id] ?? row.id;
  return (
    <section aria-label={label} className="tm-dep">
      <div className="tm-dep-main">
        <strong>{label}</strong>
        {!sharedState && (
          <output className="tm-dep-state" data-state={status}>
            {marks[status]}
            {states[status]}
          </output>
        )}
        <span className="tm-dep-meta">{facts(row, checked)}</span>
      </div>
      <div className="tm-dep-act">
        {row.instructions ? (
          <Button variant="ghost" aria-expanded={how} onClick={() => setHow(!how)}>
            {how ? "Hide instructions" : "Open instructions"}
          </Button>
        ) : null}
      </div>
      {row.reason ? <p className="tm-dep-why">{row.reason}</p> : null}
      {how && row.instructions ? (
        <p className="tm-dep-how whitespace-pre-wrap">{row.instructions}</p>
      ) : null}
    </section>
  );
}
