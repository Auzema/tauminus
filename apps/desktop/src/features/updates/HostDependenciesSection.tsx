// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useEffect, useRef, useState } from "react";
import type { ReactNode } from "react";
import { Button, Select } from "@/design/index.ts";
import { Cancelled, CheckCircle, NotInstalled, Offline, UpdateAvailable } from "@/design/icons.tsx";
import { isBusy } from "@/features/settings-dialog/write.ts";
import { InstallDialog } from "@/features/settings-dialog/InstallDialog.tsx";
import type { HostChoice } from "@/features/settings-dialog/SettingsDialog.tsx";
import type {
  HostDependenciesClient,
  HostDependencyView,
  InstallClient,
  InstallRuntime,
} from "@/ipc/index.ts";

const labels: Record<string, string> = {
  tmux: "tmux",
  herdr: "Herdr Core",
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
  unconfirmed: "Unconfirmed",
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
  unconfirmed: <NotInstalled aria-hidden="true" />,
};

/**
 * One line of facts, as the reference writes it: "Installed 3.4, available 3.5.
 * Source: apt. Needs sudo". Facts nobody has read, or that the state already
 * says, are left out. The check time shows only when it differs from the
 * section's (`checked`). The versions keep their own element.
 */
function facts(row: HostDependencyView, runtime: boolean, checked: number | null): ReactNode {
  const parts: ReactNode[] = [];
  const available =
    runtime && row.availableVersion && row.availableVersion !== row.version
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
  if (row.source) parts.push(runtime ? `Source: ${row.source}` : row.source);
  if (runtime && row.permission) parts.push(`Needs ${row.permission}`);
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

function canUpdate(row: HostDependencyView, online: boolean, checking: boolean): string | null {
  if (!online) return "Host is offline";
  if (checking) return "A dependency check is running";
  if (row.status === "checkFailed") return row.reason ?? "Check the host again";
  if (row.reason) return row.reason;
  if (row.action === "install" && row.status === "notInstalled") return null;
  if (row.action === "update" && row.status === "updateAvailable") return null;
  if (row.status === "installed") return "Check dependencies to look for an update";
  return states[row.status];
}

type Checked = ReturnType<HostDependenciesClient["check"]>;
const pendingChecks = new WeakMap<HostDependenciesClient, Map<string, Checked>>();

type Operation = { runtime: InstallRuntime; operation: "install" | "update"; recover?: boolean };
interface Props {
  client: HostDependenciesClient;
  installs?: InstallClient | undefined;
  hosts: readonly HostChoice[];
  scope?: string | undefined;
}

const local = { id: null, name: "This computer", online: true, ssh: true, endpoint: "" } as const;

export function HostDependenciesSection({ client, installs, hosts, scope }: Props) {
  const [choice, setChoice] = useState<string>();
  const selected = scope === undefined ? choice : "host:" + scope;
  const host = selected === "local" ? local : hosts.find((h) => "host:" + h.id === selected);
  if (choice !== undefined && !host && scope === undefined) setChoice(undefined);
  return (
    <section className="tm-set-upd-section" aria-label="Host dependencies">
      <div className="tm-set-subhead">
        <h3 className="tm-set-gh">Host dependencies</h3>
        {scope === undefined ? (
          <span className="tm-set-inline-label">
            <span aria-hidden="true">Host</span>
            <Select
              aria-label="Dependency host"
              placeholder="Choose a host"
              value={host ? selected : undefined}
              onChange={setChoice}
              options={[
                { value: "local", label: local.name },
                ...hosts.map((h) => ({ value: "host:" + h.id, label: h.name })),
              ]}
            />
          </span>
        ) : (
          <span>{host?.name}</span>
        )}
      </div>
      {host &&
        (host.ssh === false ? (
          <p className="tm-set-note">Dependency checks require an SSH host or This computer.</p>
        ) : (
          <HostInventory
            key={JSON.stringify([host.id, host.endpoint])}
            client={client}
            installs={installs}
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
  installs,
  host,
  endpoint,
  name,
  online,
}: Pick<Props, "client" | "installs"> & {
  host: string | null;
  endpoint: string;
  name: string;
  online: boolean;
}) {
  const [rows, setRows] = useState<HostDependencyView[]>([]);
  const [checking, setChecking] = useState(false);
  const [error, setError] = useState<string>();
  const [checkFailed, setCheckFailed] = useState(false);
  const [dialog, setDialog] = useState<Operation>();
  const [slot, setSlot] = useState<Operation>();
  const current = useRef<object>(undefined);
  const alive = useRef(false);
  const slotRead = useRef<object>(undefined);
  const readSlot = useCallback(() => {
    const mine = {};
    slotRead.current = mine;
    installs?.status(host).then(
      (status) => {
        if (!alive.current || mine !== slotRead.current) return;
        setSlot(
          status.phase === "idle"
            ? undefined
            : { runtime: "tmux", operation: status.plan?.operation ?? "install", recover: true },
        );
      },
      () => undefined,
    );
  }, [host, installs]);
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
            if (busy) readSlot();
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
    [client, host, endpoint, readSlot],
  );

  useEffect(() => {
    alive.current = true;
    read(false);
    readSlot();
    return () => {
      alive.current = false;
      current.current = undefined;
      slotRead.current = undefined;
    };
  }, [read, readSlot]);

  const busy = checking || Boolean(slot);
  const blocked = !online
    ? "Host is offline"
    : checking
      ? "A dependency check is running"
      : slot
        ? "Review the current operation first"
        : undefined;
  // The newest check of this host, said once beside its button.
  const times = rows.flatMap((row) => (row.checkedMs === null ? [] : [row.checkedMs]));
  const checked = times.length > 0 ? Math.max(...times) : null;
  const renderRow = (row: HostDependencyView) => (
    <DependencyRow
      key={row.id}
      row={row}
      checked={checked}
      blocked={blocked}
      checkFailed={checkFailed}
      online={online}
      checking={checking}
      canInstall={Boolean(installs)}
      onRun={setDialog}
    />
  );
  return (
    <>
      <div className="tm-set-subhead">
        <span className="tm-set-inline-label">
          <Button
            size="sm"
            disabled={busy || !online}
            {...(blocked ? { reason: blocked } : {})}
            onClick={() => read(true)}
          >
            {checking ? "Checking…" : "Check dependencies"}
          </Button>
          {checked !== null && !checking ? <span>Checked {checkedAt(checked)}</span> : null}
        </span>
        {slot && installs ? (
          <Button size="sm" onClick={() => setDialog(slot)}>
            View operation
          </Button>
        ) : null}
      </div>
      {!online ? <p className="tm-set-note">Host is offline</p> : null}
      {error ? (
        <p role="alert">
          {checkFailed ? "Check failed. " : ""}
          {error}
        </p>
      ) : null}
      <DependencyList
        title={null}
        rows={rows.filter((row) => row.id === "tmux" || row.id === "herdr")}
        render={renderRow}
      />
      <DependencyList
        title={`Agent CLIs on ${name}`}
        rows={rows.filter((row) => row.id !== "tmux" && row.id !== "herdr")}
        render={renderRow}
      />
      {dialog && installs ? (
        <InstallDialog
          client={installs}
          host={host}
          label={name}
          runtime={dialog.runtime}
          operation={dialog.operation}
          recover={dialog.recover}
          blocked={!online ? "Host is offline" : undefined}
          onReleased={readSlot}
          onEnded={() => {
            read(false);
            readSlot();
          }}
          onClose={() => {
            setDialog(undefined);
            readSlot();
          }}
        />
      ) : null}
    </>
  );
}

function DependencyList({
  title,
  rows,
  render,
}: {
  title: string | null;
  rows: readonly HostDependencyView[];
  render: (row: HostDependencyView) => ReactNode;
}) {
  if (rows.length === 0) return null;
  return (
    <>
      {title ? <h3 className="tm-set-gh">{title}</h3> : null}
      <div className="tm-deps">{rows.map(render)}</div>
    </>
  );
}

/** One dependency on one line, its actions at the right, as the reference lists them. */
function DependencyRow({
  row,
  checked,
  blocked,
  checkFailed,
  online,
  checking,
  canInstall,
  onRun,
}: {
  row: HostDependencyView;
  checked: number | null;
  blocked: string | undefined;
  checkFailed: boolean;
  online: boolean;
  checking: boolean;
  canInstall: boolean;
  onRun: (operation: Operation) => void;
}) {
  const [how, setHow] = useState(false);
  const runtime = row.id === "tmux" ? "tmux" : row.id === "herdr" ? "herdr-core" : undefined;
  const reason =
    blocked ?? (checkFailed ? "Check the host again" : canUpdate(row, online, checking));
  const action = row.action ?? (row.status === "notInstalled" ? "install" : "update");
  const status = checkFailed ? "checkFailed" : row.status;
  const label = labels[row.id] ?? row.id;
  return (
    <section aria-label={label} className="tm-dep">
      <div className="tm-dep-main">
        <strong>{label}</strong>
        <output className="tm-dep-state" data-state={status}>
          {marks[status]}
          {states[status]}
        </output>
        <span className="tm-dep-meta">{facts(row, runtime !== undefined, checked)}</span>
        {runtime && row.compatibility ? (
          <span className="tm-dep-meta">{row.compatibility}</span>
        ) : null}
      </div>
      <div className="tm-dep-act">
        {runtime && canInstall ? (
          <Button
            variant={reason ? "secondary" : "primary"}
            disabled={Boolean(reason)}
            {...(reason ? { reason } : {})}
            onClick={() => onRun({ runtime, operation: action })}
          >
            {action === "install" ? "Install" : "Update"}
          </Button>
        ) : null}
        {row.instructions ? (
          <Button aria-expanded={how} onClick={() => setHow(!how)}>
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
