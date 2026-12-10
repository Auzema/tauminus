// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState, type FormEvent } from "react";
import { Button } from "@/design/Button.tsx";
import { Field, TextInput } from "@/design/Field.tsx";
import { Select } from "@/design/Select.tsx";
import type { ProjectView } from "@/ipc/index.ts";
import type { ManagedLease, ManagedMachinesClient } from "@/ipc/managed-machines.ts";
import type { TaskWorktreeView } from "@/ipc/projects.ts";
import { messageOf } from "./hosts-store.ts";

function managedError(cause: unknown): string {
  if (
    typeof cause === "object" &&
    cause !== null &&
    "message" in cause &&
    typeof cause.message === "string"
  ) {
    return cause.message;
  }
  return messageOf(cause);
}

export function ManagedMachinesPanel({
  client,
  projects,
  listCheckouts,
  onBusy,
}: {
  client: ManagedMachinesClient;
  projects: readonly ProjectView[];
  listCheckouts: (projectId: string) => Promise<readonly TaskWorktreeView[]>;
  onBusy: (busy: boolean) => void;
}) {
  const [inventory, setInventory] = useState<{
    client: ManagedMachinesClient;
    revision: number;
    endpoint?: string | null;
    leases: ManagedLease[];
    error?: string;
  }>();
  const [revision, setRevision] = useState(0);
  const currentInventory =
    inventory?.client === client && inventory.revision === revision ? inventory : undefined;
  const loading = !currentInventory;
  const endpoint = currentInventory?.endpoint;
  const leases = currentInventory?.leases ?? [];
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  const [selected, setSelected] = useState<ProjectView>();
  const [tasks, setTasks] = useState<readonly TaskWorktreeView[]>();
  const [path, setPath] = useState("");
  const request = useRef(0);
  const [pin, setPin] = useState<{
    leaseId: string;
    checkoutId: string;
    configPath: string;
    address: string;
    hostKey: string;
  }>();
  const local = projects.filter((p) => !p.home && p.host === null);
  const project = local.find((p) => p.id === selected?.id && p.path === selected.path);
  const options = project
    ? [
        { value: project.path, label: project.path },
        ...(tasks ?? []).map((t) => ({ value: t.path, label: t.branch + " — " + t.path })),
      ]
    : [];
  const checkout = options.find((o) => o.value === path);
  const locked = loading || busy;

  useEffect(() => {
    let current = true;
    async function load() {
      const settings = await client.settings();
      if (!current) return;
      const rows = settings.endpoint ? await client.list(settings.endpoint) : [];
      if (current) setInventory({ client, revision, endpoint: settings.endpoint, leases: rows });
    }
    void load().catch((cause: unknown) => {
      if (current) setInventory({ client, revision, leases: [], error: managedError(cause) });
    });
    return () => {
      current = false;
    };
  }, [client, revision]);

  function refresh() {
    setPin(undefined);
    setError("");
    setRevision((n) => n + 1);
  }

  async function choose(id: string) {
    const target = local.find((p) => p.id === id);
    const version = ++request.current;
    setSelected(target);
    setTasks(undefined);
    setPath("");
    setError("");
    if (!target) return;
    try {
      const rows = await listCheckouts(target.id);
      if (version === request.current) setTasks(rows);
    } catch (cause) {
      if (version === request.current) setError(managedError(cause));
    }
  }
  async function act(task: () => Promise<void>) {
    if (!endpoint || loading || pending.current) return;
    pending.current = true;
    setBusy(true);
    onBusy(true);
    setNotice("");
    setError("");
    setPin(undefined);
    try {
      await task();
    } catch (cause) {
      if (
        typeof cause === "object" &&
        cause !== null &&
        "code" in cause &&
        cause.code === "cancelled"
      ) {
        setNotice("Cancelled.");
      } else {
        setError(managedError(cause));
      }
    } finally {
      pending.current = false;
      setBusy(false);
      onBusy(false);
    }
  }
  function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!project || !checkout || !endpoint) return;
    const ttlHours = Number(new FormData(event.currentTarget).get("ttlHours"));
    if (!Number.isSafeInteger(ttlHours) || ttlHours < 1 || ttlHours > 24) return;
    const ask = { projectId: project.id, checkout: path === project.path ? null : path, ttlHours };
    void act(async () => {
      const lease = await client.create(ask, endpoint);
      setInventory((old) =>
        old?.client === client && old.revision === revision
          ? { ...old, leases: [...old.leases.filter((r) => r.leaseId !== lease.leaseId), lease] }
          : old,
      );
      setNotice("Managed lease " + lease.leaseId + " is " + lease.status + ".");
    });
  }

  return (
    <section aria-label="Managed worktree machines" className="flex flex-col gap-3">
      {loading && <output>Reading managed machines…</output>}
      {endpoint === null && <p>Configure a managed service endpoint to launch a machine.</p>}
      {endpoint && (
        <>
          <p>
            Service endpoint: <code>{endpoint}</code>
          </p>
          <p>
            Your code runs on the operator’s machines. The service retains the checkout ID, lease
            and VM IDs, expiry, and verified public host key until the provider confirms cleanup.
          </p>
          <form onSubmit={create}>
            <fieldset disabled={locked} className="m-0 flex min-w-0 flex-col gap-2 border-0 p-0">
              <Field label="Managed project">
                {(control) => (
                  <Select
                    {...control}
                    value={project?.id}
                    placeholder="Choose a local project"
                    options={local.map((p) => ({ value: p.id, label: p.name + " — " + p.path }))}
                    onChange={(id) => void choose(id)}
                  />
                )}
              </Field>
              {project && (
                <Field label="Managed checkout">
                  {(control) => (
                    <Select
                      {...control}
                      value={checkout?.value}
                      disabled={tasks === undefined}
                      placeholder="Choose a checkout"
                      options={options}
                      onChange={setPath}
                    />
                  )}
                </Field>
              )}
              <Field label="Managed expiry (hours)">
                {(control) => (
                  <TextInput
                    {...control}
                    name="ttlHours"
                    type="number"
                    min={1}
                    max={24}
                    step={1}
                    required
                    defaultValue={1}
                  />
                )}
              </Field>
              <Button type="submit" disabled={locked || !project || !checkout}>
                Review managed launch
              </Button>
            </fieldset>
          </form>
          {leases.map((lease) => (
            <fieldset
              key={lease.leaseId}
              aria-label={`Lease ${lease.leaseId}`}
              className="m-0 min-w-0 border-0 p-0"
            >
              <p>
                Lease <code>{lease.leaseId}</code> · checkout <code>{lease.checkoutId}</code> ·{" "}
                {lease.status} · expires {new Date(lease.expiresAt * 1000).toLocaleString()}
              </p>
              <Button
                disabled={locked || lease.status !== "active"}
                onClick={() =>
                  void act(async () => {
                    const ssh = await client.ssh(lease.leaseId, lease.checkoutId, endpoint);
                    setPin({ ...ssh, leaseId: lease.leaseId, checkoutId: lease.checkoutId });
                  })
                }
              >
                Verify SSH host key
              </Button>
              <Button
                disabled={locked}
                onClick={() =>
                  void act(async () => {
                    await client.remove(lease.leaseId, lease.checkoutId, endpoint);
                    setNotice("Cleanup requested for " + lease.leaseId + ".");
                    refresh();
                  })
                }
              >
                Review lease cleanup
              </Button>
              {pin?.leaseId === lease.leaseId && pin.checkoutId === lease.checkoutId && (
                <dl>
                  <dt>SSH address</dt>
                  <dd>{pin.address}</dd>
                  <dt>Verified host key</dt>
                  <dd>
                    <code>{pin.hostKey}</code>
                  </dd>
                  <dt>SSH configuration</dt>
                  <dd>
                    <code>{pin.configPath}</code>
                  </dd>
                </dl>
              )}
            </fieldset>
          ))}
        </>
      )}
      <Button disabled={locked} onClick={refresh}>
        Refresh managed machines
      </Button>
      {(error || currentInventory?.error) && <p role="alert">{error || currentInventory?.error}</p>}
      {notice && <output>{notice}</output>}
    </section>
  );
}
