// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState, type FormEvent } from "react";
import { Button } from "@/design/Button.tsx";
import { Field, TextInput } from "@/design/Field.tsx";
import { Select } from "@/design/Select.tsx";
import type { ProjectView } from "@/ipc/index.ts";
import type { TaskWorktreeView } from "@/ipc/projects.ts";
import type { AzureClient, AzureScope, AzureMachine, AzureSsh } from "@/ipc/azure-machines.ts";
import { tauriLinks } from "@/ipc/links.ts";
import { messageOf } from "./hosts-store.ts";

const fields = [
  ["image", "Linux image (publisher:offer:sku:version)"],
  ["size", "VM size"],
  ["network", "Lab virtual network"],
  ["subnet", "Lab subnet"],
  ["login", "Linux login"],
  ["publicKey", "Ed25519 login public key"],
] as const;
const blank: AzureScope = { subscription: "", group: "", lab: "" };
export function AzureMachinesPanel({
  client,
  projects,
  listCheckouts,
  onBusy,
}: {
  client: AzureClient;
  onBusy: (busy: boolean) => void;
  projects: readonly ProjectView[];
  listCheckouts: (id: string) => Promise<readonly TaskWorktreeView[]>;
}) {
  const local = projects.filter((p) => !p.home && p.host === null);
  const [scope, setScope] = useState<AzureScope>(blank);
  const [saved, setSaved] = useState<AzureScope[]>([]);
  const [project, setProject] = useState("");
  const [checkout, setCheckout] = useState("");
  const [tasks, setTasks] = useState<readonly TaskWorktreeView[]>([]);
  const [rows, setRows] = useState<AzureMachine[]>([]);
  const [ssh, setSsh] = useState<{ identity: string; value: AzureSsh }>();
  const [message, setMessage] = useState("");
  const [busy, setBusy] = useState(false);
  const pending = useRef(false);
  const selection = useRef(0);
  useEffect(() => {
    let active = true;
    void client.scopes().then(
      (value) => {
        if (active) setSaved(value);
      },
      (error) => {
        if (active) setMessage(messageOf(error));
      },
    );
    return () => {
      active = false;
    };
  }, [client]);
  const current = local.find((p) => p.id === project);
  async function chooseProject(id: string) {
    const version = ++selection.current;
    setProject(id);
    setCheckout("");
    setTasks([]);
    try {
      const next = await listCheckouts(id);
      if (version === selection.current) setTasks(next);
    } catch (error) {
      if (version === selection.current) setMessage(messageOf(error));
    }
  }
  function selectScope(next: AzureScope) {
    setScope(next);
    setRows([]);
    setSsh(undefined);
    setMessage("");
  }
  async function run(task: () => Promise<void>) {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    onBusy(true);
    setMessage("");
    setSsh(undefined);
    try {
      await task();
    } catch (error) {
      setMessage(messageOf(error));
    } finally {
      pending.current = false;
      setBusy(false);
      onBusy(false);
    }
  }
  async function refresh() {
    const list = await client.list(scope);
    setRows(list.machines);
    setMessage(
      list.incomplete
        ? "Some Azure VMs could not be identified. New launches require a complete inventory."
        : list.machines.length
          ? ""
          : "No tagged VMs were found in this lab.",
    );
  }
  function submit(e: FormEvent<HTMLFormElement>) {
    e.preventDefault();
    if (!current) return;
    const data = new FormData(e.currentTarget);
    const field = (name: string) => {
      const v = data.get(name);
      return typeof v === "string" ? v.trim() : "";
    };
    void run(async () => {
      const vm = await client.create({
        scope,
        project: current.id,
        checkout: checkout || null,
        image: field("image"),
        size: field("size"),
        network: field("network"),
        subnet: field("subnet"),
        login: field("login"),
        publicKey: field("publicKey"),
        ttlHours: Number(field("ttlHours")),
      });
      setRows((old) => [...old.filter((r) => r.identity !== vm.identity), vm]);
      setMessage(`Azure acknowledged ${vm.name}.`);
      setSaved(await client.scopes());
    });
  }
  return (
    <section aria-label="Azure DevTest Labs" className="flex flex-col gap-3">
      <p>
        Use an existing Azure Public Cloud DevTest Lab. Azure deletes expired VMs within 24 hours of
        the selected expiry. Check the lab for remaining charges.
      </p>
      <fieldset disabled={busy} className="grid gap-2 border-0 sm:grid-cols-2">
        {saved.length > 0 && (
          <Field label="Saved lab">
            {(control) => (
              <Select
                {...control}
                value={undefined}
                placeholder="Choose a saved lab"
                options={saved.map((s, i) => ({
                  value: String(i),
                  label: `${s.lab} — ${s.group} — ${s.subscription}`,
                }))}
                onChange={(v) => {
                  const next = saved[Number(v)];
                  if (next) selectScope(next);
                }}
              />
            )}
          </Field>
        )}
        {(
          [
            ["subscription", "Azure subscription ID"],
            ["group", "Resource group"],
            ["lab", "DevTest Lab"],
          ] as const
        ).map(([name, label]) => (
          <Field key={name} label={label}>
            {(control) => (
              <TextInput
                {...control}
                value={scope[name]}
                onChange={(e) => selectScope({ ...scope, [name]: e.currentTarget.value })}
              />
            )}
          </Field>
        ))}
      </fieldset>
      <Button disabled={busy || !scope.lab} onClick={() => void run(refresh)}>
        Find tagged Azure VMs
      </Button>
      <details>
        <summary>Create an Azure VM</summary>
        <form onSubmit={submit}>
          <fieldset disabled={busy} className="grid gap-2 border-0 sm:grid-cols-2">
            <Field label="Local project">
              {(control) => (
                <Select
                  {...control}
                  value={project}
                  onChange={(id) => void chooseProject(id)}
                  placeholder="Choose a project"
                  options={local.map((p) => ({ value: p.id, label: p.name }))}
                />
              )}
            </Field>
            {current && (
              <Field label="Checkout">
                {(control) => (
                  <Select
                    {...control}
                    value={checkout || current.path}
                    onChange={(p) => setCheckout(p === current.path ? "" : p)}
                    options={[
                      { value: current.path, label: current.path },
                      ...tasks.map((t) => ({ value: t.path, label: t.path })),
                    ]}
                  />
                )}
              </Field>
            )}
            {fields.map(([name, label]) => (
              <Field key={name} label={label}>
                {(control) => <TextInput {...control} name={name} required />}
              </Field>
            ))}
            <Field label="Expiry (hours)">
              {(control) => (
                <TextInput
                  {...control}
                  type="number"
                  min={1}
                  max={24}
                  defaultValue={1}
                  name="ttlHours"
                  required
                />
              )}
            </Field>
            <Button type="submit" disabled={!current || !scope.lab}>
              Review Azure launch
            </Button>
          </fieldset>
        </form>
      </details>
      <p>
        SSH requires a route to the lab’s private network and boot diagnostics containing
        cloud-init’s full Ed25519 host key. For early deletion, verify the VM identity in Azure
        DevTest Labs.
      </p>
      {rows.map((vm) => (
        <div key={vm.identity}>
          <strong>{vm.name}</strong>
          <p>
            VM identity <code>{vm.identity}</code>
          </p>
          <p>
            Expiry{" "}
            <time dateTime={new Date(vm.expiry * 1000).toISOString()}>
              {new Date(vm.expiry * 1000).toLocaleString()}
            </time>
          </p>
          <Button
            disabled={busy}
            onClick={() =>
              void run(async () => setSsh({ identity: vm.identity, value: await client.ssh(vm) }))
            }
          >
            Prepare pinned Azure SSH
          </Button>
          <Button
            disabled={busy}
            onClick={() =>
              void run(async () => {
                const url = await client.cleanupPage(vm);
                await tauriLinks.open(url);
              })
            }
          >
            Review cleanup in Azure
          </Button>
          {ssh?.identity === vm.identity && (
            <p>
              Use{" "}
              <code>
                ssh -F &quot;{ssh.value.configPath}&quot; -l LOGIN {ssh.value.address}
              </code>
              .
            </p>
          )}
        </div>
      ))}
      {message && <output>{message}</output>}
    </section>
  );
}
