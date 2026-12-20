// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type FormEvent, useEffect, useRef, useState, useSyncExternalStore } from "react";

import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { Field, TextInput } from "@/design/Field.tsx";
import { Select } from "@/design/Select.tsx";
import type {
  CloudMachineProvider as Provider,
  CloudMachineScope,
  CloudMachineSshView,
} from "@/ipc/cloud-machines.ts";
import { type ProjectView, SessionCommandError } from "@/ipc/index.ts";
import type { TaskWorktreeView } from "@/ipc/projects.ts";
import {
  type CloudMachinesStore,
  machineKey,
  providerName,
  scopeLabel,
} from "./cloud-machines-store.ts";
import { messageOf } from "./hosts-store.ts";
import { AzureMachinesPanel } from "./AzureMachinesPanel.tsx";
import { azureMachines } from "@/ipc/azure-machines.ts";
import { managedMachines } from "@/ipc/managed-machines.ts";
import { ManagedMachinesPanel } from "./ManagedMachinesPanel.tsx";

type FieldSpec = [string, string, string];
const launchFields: FieldSpec[] = [
  ["imageId", "Linux AMI ID", "ami-…"],
  ["instanceType", "Instance type", "t3.micro"],
  ["subnetId", "Subnet ID", "subnet-…"],
  ["securityGroupId", "Security group ID", "sg-…"],
  ["keyName", "Existing EC2 key pair name", ""],
];

const googleLaunchFields: FieldSpec[] = [
  ["machineType", "Machine type", "e2-micro"],
  ["subnet", "Subnet", "default"],
];
const googleScopeFields: FieldSpec[] = [
  ["project", "Google Cloud project ID", "my-project"],
  ["zone", "Compute Engine zone", "us-central1-a"],
];
const scopeFields: FieldSpec[] = [
  ["profile", "AWS CLI profile", "default"],
  ["account", "AWS account ID", "12-digit account ID"],
  ["region", "AWS region", "us-east-1"],
];

const launchChoices = [
  ["ec2", "aws", "New EC2 machine"],
  ["google", "gcloud", "New Google Cloud machine"],
  ["digitalocean", "doctl", "New DigitalOcean Droplet"],
] as const;
const doScopeFields: FieldSpec[] = [
  ["context", "doctl context", "default"],
  ["team", "DigitalOcean team UUID", ""],
  ["region", "Droplet region", "nyc3"],
];
const doLaunchFields: FieldSpec[] = [
  ["dropletSize", "Droplet size", "s-1vcpu-1gb"],
  ["sshKeyId", "Team SSH key ID", ""],
];

function ScopeFields({ provider }: { provider: Provider }) {
  return (
    <div className="grid gap-2 sm:grid-cols-3">
      {(provider === "digitalocean"
        ? doScopeFields
        : provider === "google"
          ? googleScopeFields
          : scopeFields
      ).map(([name, label, placeholder]) => (
        <Field key={name} label={label}>
          {(control) => (
            <TextInput
              {...control}
              name={name}
              required
              placeholder={placeholder}
              pattern={name === "account" ? "[0-9]{12}" : undefined}
            />
          )}
        </Field>
      ))}
    </div>
  );
}

function value(data: FormData, name: string): string {
  const input = data.get(name);
  return typeof input === "string" ? input.trim() : "";
}

function readScope(data: FormData, provider: Provider): CloudMachineScope {
  if (provider === "digitalocean")
    return {
      context: value(data, "context"),
      team: value(data, "team"),
      region: value(data, "region"),
    };
  if (provider === "google") return { project: value(data, "project"), zone: value(data, "zone") };
  return {
    profile: value(data, "profile"),
    account: value(data, "account"),
    region: value(data, "region"),
  };
}

export function CloudMachinesDialog({
  store,
  projects,
  listCheckouts,
  onClose,
}: {
  store: CloudMachinesStore;
  projects: readonly ProjectView[];
  listCheckouts: (projectId: string) => Promise<readonly TaskWorktreeView[]>;
  onClose: () => void;
}) {
  const inventory = useSyncExternalStore(store.subscribe, store.getSnapshot);
  useEffect(() => {
    const current = store.getSnapshot();
    if (!current.loading && current.providers === undefined) void store.refresh();
  }, [store]);
  const [creating, setCreating] = useState<Provider>();
  const digitalOcean = creating === "digitalocean";
  const google = creating === "google";
  const [azure, setAzure] = useState(false);
  const [managed, setManaged] = useState(false);
  const [azureBusy, setAzureBusy] = useState(false);
  const [selectedProject, setSelectedProject] = useState<ProjectView>();
  const [checkout, setCheckout] = useState<string>();
  const [checkouts, setCheckouts] = useState<readonly TaskWorktreeView[]>();
  const [checkoutError, setCheckoutError] = useState("");
  const lookup = useRef(0);
  const local = projects.filter((project) => project.host === null && !project.home);
  const project = local.find(
    (entry) => entry.id === selectedProject?.id && entry.path === selectedProject.path,
  );
  const checkoutOptions = project
    ? [
        { value: project.path, label: `Project checkout — ${project.path}` },
        ...(checkouts ?? []).map((task) => ({
          value: task.path,
          label: `${task.branch} — ${task.path}`,
        })),
      ]
    : [];
  const chosenCheckout = checkoutOptions.find((entry) => entry.value === checkout);

  async function chooseProject(id: string) {
    const selected = local.find((entry) => entry.id === id);
    const request = ++lookup.current;
    setSelectedProject(selected);
    setCheckout(undefined);
    setCheckouts(undefined);
    setCheckoutError("");
    if (!selected) return;
    try {
      const entries = await listCheckouts(id);
      if (lookup.current === request) setCheckouts(entries);
    } catch (failure) {
      if (lookup.current === request) {
        setCheckouts([]);
        setCheckoutError(`Could not list registered task checkouts: ${messageOf(failure)}`);
      }
    }
  }
  const [busy, setBusy] = useState(false);
  const [refreshing, setRefreshing] = useState(false);
  const pending = useRef(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const [pinned, setPinned] = useState<{ key: string; ssh: CloudMachineSshView }>();
  const locked = azureBusy || busy || inventory.loading;

  function switchForm(show?: Provider) {
    setCreating(show);
    setError("");
    setNotice("");
    setPinned(undefined);
  }

  async function run(action: () => Promise<void>, refresh = false) {
    if (pending.current || store.getSnapshot().loading) return;
    pending.current = true;
    setRefreshing(refresh);
    setBusy(true);
    setError("");
    setNotice("");
    setPinned(undefined);
    try {
      await action();
    } catch (failure) {
      if (failure instanceof SessionCommandError && failure.code === "cancelled") {
        setNotice("Cancelled.");
      } else {
        setError(messageOf(failure));
      }
    } finally {
      pending.current = false;
      setRefreshing(false);
      setBusy(false);
    }
  }

  function create(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!project || !chosenCheckout || !creating || !inventory.providers?.includes(creating))
      return;
    const form = new FormData(event.currentTarget);
    const ask = {
      scope: readScope(form, creating),
      worktree: project.id,
      checkout: chosenCheckout.value === project.path ? null : chosenCheckout.value,
      ...(digitalOcean
        ? { dropletSize: value(form, "dropletSize"), sshKeyId: value(form, "sshKeyId") }
        : google
          ? { machineType: value(form, "machineType"), subnet: value(form, "subnet") }
          : {
              imageId: value(form, "imageId"),
              instanceType: value(form, "instanceType"),
              subnetId: value(form, "subnetId"),
              securityGroupId: value(form, "securityGroupId"),
              keyName: value(form, "keyName"),
            }),
      ttlHours: Number(value(form, "ttlHours")),
    };
    void run(async () => {
      const machine = await store.client.create(ask);
      store.remember(machine);
      setCreating(undefined);
      setNotice(`${providerName(machine.scope)} acknowledged instance ${machine.instanceId}.`);
    });
  }

  function find(event: FormEvent<HTMLFormElement>, provider: Provider) {
    event.preventDefault();
    if (!inventory.providers?.includes(provider)) return;
    const scope = readScope(new FormData(event.currentTarget), provider);
    void run(() => store.refresh(scope));
  }

  return (
    <Dialog
      title="Worktree machines"
      size="md"
      onClose={onClose}
      dismissBlocked={
        (azureBusy || busy) && !inventory.loading
          ? "Wait for the current request to finish"
          : undefined
      }
    >
      <div className="flex flex-col gap-3">
        <Field label="Provisioning">
          {(control) => (
            <Select
              {...control}
              value={managed ? "managed" : "cli"}
              disabled={locked}
              options={[
                { value: "cli", label: "My cloud CLI" },
                { value: "managed", label: "Managed service" },
              ]}
              onChange={(mode) => {
                setManaged(mode === "managed");
                setError("");
                setNotice("");
                setPinned(undefined);
              }}
            />
          )}
        </Field>
        {!managed && (
          <Button disabled={locked} onClick={() => setAzure(!azure)}>
            {azure ? "Back to other cloud CLIs" : "Azure DevTest Labs"}
          </Button>
        )}
        {managed ? (
          <ManagedMachinesPanel
            client={managedMachines}
            projects={projects}
            listCheckouts={listCheckouts}
            onBusy={setAzureBusy}
          />
        ) : azure ? (
          <AzureMachinesPanel
            client={azureMachines}
            onBusy={setAzureBusy}
            projects={projects}
            listCheckouts={listCheckouts}
          />
        ) : creating ? (
          <form onSubmit={create} className="flex flex-col gap-3">
            {digitalOcean ? (
              <p>
                Launch one billable Ubuntu 24.04 Droplet in the selected team. The guest powers off
                at expiry. This desktop deletes the verified Droplet at expiry or when next opened.
                Check for leftovers after an unconfirmed launch. DigitalOcean bills until deletion.
                SSH setup requires the public key from its authenticated Recovery Console.
              </p>
            ) : google ? (
              <p>
                Launch one billable Debian 12 VM in your Google Cloud project. Compute Engine
                schedules deletion of the VM and its boot disk at expiry. Stopping or suspending it
                early clears the termination time. Disk charges continue until the disks are
                deleted. Check Compute Engine and manually clean up any remaining VM and disks. Use
                a subnet with SSH access and an existing OS Login account and SSH public key.
              </p>
            ) : (
              <>
                <p>
                  Launch one billable EC2 instance in your AWS account. The expiry timer runs inside
                  the guest. Charges can continue if the instance is stopped or fails to boot. Check
                  the inventory after expiry and terminate any leftover instance.
                </p>
                <p>
                  Your AMI can retain EBS volumes after termination, and AWS continues to charge for
                  them. In EC2 Volumes, select this account and region and filter by the{" "}
                  <code>tauminus:worktree</code> tag. Verify the data before deleting a volume.
                </p>
              </>
            )}
            <fieldset disabled={locked} className="m-0 flex min-w-0 flex-col gap-3 border-0 p-0">
              <Field
                label="Local project"
                hint={
                  local.length ? undefined : "Add a local project in Hosts to launch a machine."
                }
              >
                {(control) => (
                  <Select
                    {...control}
                    value={project?.id}
                    onChange={(id) => void chooseProject(id)}
                    disabled={locked || !local.length}
                    placeholder="Choose a project folder"
                    options={local.map((entry) => ({
                      value: entry.id,
                      label: `${entry.name} — ${entry.path}`,
                    }))}
                  />
                )}
              </Field>
              {project && (
                <Field
                  label="Checkout"
                  hint={checkouts === undefined ? "Loading registered task checkouts…" : undefined}
                >
                  {(control) => (
                    <Select
                      {...control}
                      value={chosenCheckout?.value}
                      onChange={setCheckout}
                      disabled={locked || checkouts === undefined}
                      options={checkoutOptions}
                      placeholder="Choose a checkout"
                    />
                  )}
                </Field>
              )}
              {project && checkoutError && <p role="alert">{checkoutError}</p>}
              <ScopeFields provider={creating} />
              <div className="grid gap-2 sm:grid-cols-2">
                {(digitalOcean ? doLaunchFields : google ? googleLaunchFields : launchFields).map(
                  ([name, label, placeholder]) => (
                    <Field key={name} label={label}>
                      {(control) => (
                        <TextInput {...control} required name={name} placeholder={placeholder} />
                      )}
                    </Field>
                  ),
                )}
                <Field label="Expiry (hours)">
                  {(control) => (
                    <TextInput
                      {...control}
                      name="ttlHours"
                      required
                      type="number"
                      min={1}
                      max={24}
                      defaultValue={1}
                    />
                  )}
                </Field>
              </div>
            </fieldset>
            <p className="text-xs text-muted">
              {digitalOcean ? (
                "The limit is one Droplet per worktree and four per team and region on this desktop."
              ) : google ? (
                "The limit is one instance per worktree and four per Google Cloud project on this desktop."
              ) : (
                <>
                  Choose a Nitro instance and a Linux AMI with cloud-init, systemd and an Ed25519
                  SSH host key. The limit is one instance per worktree and four per account and
                  region on this desktop.
                </>
              )}
            </p>
            <div className="flex flex-wrap gap-2">
              <Button onClick={() => switchForm()} disabled={locked}>
                Back to machines
              </Button>
              <Button
                type="submit"
                variant="primary"
                disabled={locked || !chosenCheckout || !inventory.providers?.includes(creating)}
              >
                Review launch
              </Button>
            </div>
          </form>
        ) : (
          <>
            <div className="flex flex-wrap gap-2">
              {launchChoices.map(([provider, cli, label]) => (
                <Button
                  key={provider}
                  variant={provider === "ec2" ? "primary" : "secondary"}
                  disabled={locked || !inventory.providers?.includes(provider)}
                  {...(!inventory.providers?.includes(provider) && {
                    reason: `Requires the ${cli} CLI`,
                  })}
                  onClick={() => switchForm(provider)}
                >
                  {label}
                </Button>
              ))}
              <Button
                busy={refreshing}
                disabled={locked}
                onClick={() => void run(() => store.refresh(), true)}
              >
                Refresh inventory
              </Button>
            </div>
            {inventory.loading && (
              <output className={refreshing ? "sr-only" : undefined}>
                Checking tagged instances…
              </output>
            )}
            {(!inventory.loading || refreshing) &&
              !inventory.errors.length &&
              !inventory.machines.length && (
                <p>No tagged instances found in the checked cloud scopes.</p>
              )}
            {inventory.errors.map((failure) => (
              <p key={failure} role="alert">
                {failure}
              </p>
            ))}
            <ul className="m-0 flex list-none flex-col gap-2 p-0">
              {inventory.machines.map((machine) => {
                const key = machineKey(machine);
                const worktree = projects.find((entry) => entry.id === machine.projectId);
                const ssh = !machine.cleanupReason && pinned?.key === key ? pinned.ssh : undefined;
                const expiry = new Date(machine.expiresAt * 1000);
                return (
                  <li key={key} className="flex flex-col gap-1 rounded-md border border-line p-2">
                    <strong>{machine.instanceId}</strong>
                    <span>{scopeLabel(machine.scope)}</span>
                    <span>
                      Worktree{" "}
                      {machine.checkout ??
                        (worktree ? `${worktree.name} — ${worktree.path}` : machine.worktree)}
                    </span>
                    <span>
                      {machine.cleanupReason ? "Requested expiry" : "Expiry"}{" "}
                      <time dateTime={expiry.toISOString()}>{expiry.toLocaleString()}</time>
                    </span>
                    {machine.cleanupReason && <p role="alert">{machine.cleanupReason}</p>}
                    {!machine.localReceiptOnly && (
                      <span>{machine.address ?? "Waiting for an instance address"}</span>
                    )}
                    {machine.localReceiptOnly && "team" in machine.scope ? (
                      <p>
                        Open DigitalOcean team <code>{machine.scope.team}</code> and check Droplet
                        ID <code>{machine.instanceId}</code> in <code>{machine.scope.region}</code>.
                        Refresh the inventory after manual cleanup.
                      </p>
                    ) : (
                      <div className="flex flex-wrap gap-2">
                        {"team" in machine.scope ? (
                          <form
                            onSubmit={(event) => {
                              event.preventDefault();
                              const line = value(new FormData(event.currentTarget), "consoleLine");
                              void run(async () =>
                                setPinned({ key, ssh: await store.client.ssh(machine, line) }),
                              );
                            }}
                          >
                            <p>
                              Open the authenticated Recovery Console for Droplet{" "}
                              {machine.instanceId} in team {machine.scope.team}. If you only have an
                              SSH key, set a local password with Reset Root in the DigitalOcean
                              control panel. As root, run{" "}
                              <code>cat /var/lib/tauminus-worktree/console-host-key</code> and copy
                              the complete line.
                            </p>
                            <Field label="Recovery Console host-key line">
                              {(control) => (
                                <TextInput
                                  {...control}
                                  name="consoleLine"
                                  required
                                  maxLength={512}
                                  disabled={locked}
                                />
                              )}
                            </Field>
                            <Button
                              type="submit"
                              size="sm"
                              disabled={
                                locked || !machine.address || Boolean(machine.cleanupReason)
                              }
                            >
                              Review console pin
                            </Button>
                          </form>
                        ) : (
                          <Button
                            size="sm"
                            disabled={locked || !machine.address || Boolean(machine.cleanupReason)}
                            onClick={() =>
                              void run(async () =>
                                setPinned({ key, ssh: await store.client.ssh(machine) }),
                              )
                            }
                          >
                            Prepare pinned SSH
                          </Button>
                        )}
                        {"project" in machine.scope ? (
                          <details>
                            <summary>Manual cleanup in Compute Engine</summary>
                            <p>
                              Open VM instances in Google Cloud project{" "}
                              <code>{machine.scope.project}</code>, zone{" "}
                              <code>{machine.scope.zone}</code>. Find{" "}
                              <code>tauminus-{machine.clientToken}</code> (inventory ID{" "}
                              <code>{machine.instanceId}</code>).{" "}
                              {machine.originalInstanceId ? (
                                <>
                                  Compare it with the original instance ID{" "}
                                  <code>{machine.originalInstanceId}</code>. If the IDs differ,
                                  leave the current VM in place.
                                </>
                              ) : (
                                <>
                                  This device has no recorded original instance ID. Verify the ID
                                  against the original launch records before deleting.
                                </>
                              )}{" "}
                              Review any remaining disks and their charges.
                            </p>
                          </details>
                        ) : (
                          <Button
                            size="sm"
                            variant="danger"
                            disabled={locked}
                            onClick={() =>
                              void run(async () => {
                                await store.client.terminate(machine);
                                setNotice(
                                  `${providerName(machine.scope)} accepted termination for ${machine.instanceId}.`,
                                );
                                await store.refresh();
                              })
                            }
                          >
                            Review termination
                          </Button>
                        )}
                      </div>
                    )}
                    {ssh && (
                      <div className="mt-1 break-all" aria-live="polite">
                        <p>SSH host key pinned from the {providerName(machine.scope)} console.</p>
                        <p>
                          Run <code>ssh -F &quot;CONFIG_PATH&quot; -l LOGIN ADDRESS</code> with your
                          instance login and the values below. If needed, add{" "}
                          <code>-i &quot;KEY_PATH&quot;</code> for your SSH key.
                        </p>
                        <dl>
                          <dt>Config path</dt>
                          <dd>
                            <code>{ssh.configPath}</code>
                          </dd>
                          <dt>Address</dt>
                          <dd>
                            <code>{ssh.address}</code>
                          </dd>
                          <dt>Pinned host key</dt>
                          <dd>
                            <code>{ssh.hostKey}</code>
                          </dd>
                        </dl>
                      </div>
                    )}
                  </li>
                );
              })}
            </ul>
            {inventory.emptySaved.length > 0 && (
              <details>
                <summary>Saved cloud scopes with no tagged instances</summary>
                {inventory.emptySaved.map((scope) => (
                  <div key={scopeLabel(scope)} className="flex flex-wrap items-center gap-2 py-1">
                    <span>{scopeLabel(scope)}</span>
                    <Button
                      size="sm"
                      disabled={locked}
                      aria-label={`Forget ${scopeLabel(scope)}`}
                      onClick={() =>
                        void run(async () => {
                          await store.forget(scope);
                          setNotice(`Forgot ${scopeLabel(scope)}.`);
                        })
                      }
                    >
                      Forget scope
                    </Button>
                  </div>
                ))}
              </details>
            )}
            {launchChoices.map(([provider, cli]) => (
              <details key={provider}>
                <summary>
                  {provider === "digitalocean"
                    ? "Check another DigitalOcean team or region"
                    : provider === "google"
                      ? "Check another Google Cloud project"
                      : "Check another AWS account or region"}
                </summary>
                <form
                  className="mt-2 flex flex-col items-start gap-2"
                  onSubmit={(event) => find(event, provider)}
                >
                  <fieldset disabled={locked} className="m-0 min-w-0 border-0 p-0">
                    <ScopeFields provider={provider} />
                  </fieldset>
                  <Button
                    type="submit"
                    disabled={locked || !inventory.providers?.includes(provider)}
                    {...(!inventory.providers?.includes(provider) && {
                      reason: `Requires the ${cli} CLI`,
                    })}
                  >
                    {provider === "digitalocean"
                      ? "Find tagged Droplets"
                      : provider === "google"
                        ? "Find Google Cloud instances"
                        : "Find tagged instances"}
                  </Button>
                </form>
              </details>
            ))}
          </>
        )}
        {error && (
          <p role="alert" className="break-words text-danger">
            {error}
          </p>
        )}
        {notice && <output>{notice}</output>}
      </div>
    </Dialog>
  );
}
