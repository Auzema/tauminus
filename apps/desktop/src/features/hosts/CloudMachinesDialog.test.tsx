// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";

import type {
  CloudMachineAsk,
  CloudMachineScope,
  CloudMachinesClient,
  CloudMachineView,
} from "@/ipc/cloud-machines.ts";
import { type ProjectView, SessionCommandError } from "@/ipc/index.ts";
import { managedMachines, type ManagedLease } from "@/ipc/managed-machines.ts";
import { CloudMachinesDialog } from "./CloudMachinesDialog.tsx";
import { CloudMachinesStore } from "./cloud-machines-store.ts";

const scope = { profile: "fixture", account: "012345678901", region: "us-east-1" };
const local: ProjectView = {
  id: "project-1",
  name: "Docs",
  path: "/work/docs",
  host: null,
  hostKnown: true,
  home: false,
  order: 0,
  origin: { kind: "manual" },
};
const machine: CloudMachineView = {
  scope,
  worktree: local.id,
  projectId: local.id,
  checkout: null,
  instanceId: "i-01234567",
  clientToken: "receipt-1",
  expiresAt: 2_100_000_000,
  address: "192.0.2.5",
};
const pin = {
  configPath: "/fixtures/pinned ssh/config",
  address: "192.0.2.5",
  hostKey: "ssh-ed25519 fixture",
};
const cancelled = new SessionCommandError({ code: "cancelled", message: "Cancelled" });

function fixture() {
  return {
    scopes: vi.fn<CloudMachinesClient["scopes"]>(async (): Promise<CloudMachineScope[]> => [scope]),
    list: vi.fn<CloudMachinesClient["list"]>(async () => ({ machines: [], incomplete: false })),
    forget: vi.fn<CloudMachinesClient["forget"]>(async () => {}),
    create: vi.fn<CloudMachinesClient["create"]>(async (_ask: CloudMachineAsk) => machine),
    terminate: vi.fn<CloudMachinesClient["terminate"]>(async (_machine: CloudMachineView) => {}),
    ssh: vi.fn<CloudMachinesClient["ssh"]>(async (_machine: CloudMachineView) => pin),
  } satisfies CloudMachinesClient;
}

async function show(client: CloudMachinesClient) {
  const store = new CloudMachinesStore(client);
  const notify = vi.fn<(message: string) => void>();
  await store.startup(notify);
  await render(
    <CloudMachinesDialog
      store={store}
      listCheckouts={async () => [
        { branch: "task/alpha", path: "/work/docs-a" },
        { branch: "task/beta", path: "/work/docs-b" },
      ]}
      projects={[local, { ...local, id: "remote", name: "Remote", host: "host-1" }]}
      onClose={() => {}}
    />,
  );
  return notify;
}
const button = (name: string) => page.getByRole("button", { name, exact: true });

it("reviews a billable launch for the selected local project and keeps the form after cancellation", async () => {
  const client = fixture();
  client.create
    .mockRejectedValueOnce(cancelled)
    .mockRejectedValueOnce(new Error("EC2 receipt unavailable"))
    .mockResolvedValue({ ...machine, worktree: "checkout-b", checkout: "/work/docs-b" });
  await show(client);
  await button("New EC2 machine").click();
  await expect.element(page.getByText("Launch one billable", { exact: false })).toBeVisible();
  await expect.element(page.getByText(/stopped or fails to boot/u)).toBeVisible();
  await expect.element(page.getByText(/retain EBS volumes after termination/u)).toBeVisible();
  await expect.element(page.getByText("tauminus:worktree", { exact: true })).toBeVisible();
  await expect
    .element(page.getByText(/cloud-init, systemd and an Ed25519 SSH host key/u))
    .toBeVisible();
  await button("Local project").click();
  expect(page.getByRole("option", { name: /Remote/u }).elements()).toHaveLength(0);
  await page.getByRole("option", { name: /Docs/u }).click();
  await button("Checkout").click();
  await page.getByRole("option", { name: /task\/alpha/u }).click();
  await page.getByLabelText("AWS CLI profile", { exact: true }).fill(scope.profile);
  await page.getByLabelText("AWS account ID", { exact: true }).fill(scope.account);
  await page.getByLabelText("AWS region", { exact: true }).fill(scope.region);
  await page.getByLabelText("Linux AMI ID", { exact: true }).fill("ami-12345678");
  await page.getByLabelText("Instance type", { exact: true }).fill("t3.micro");
  await page.getByLabelText("Subnet ID", { exact: true }).fill("subnet-12345678");
  await page.getByLabelText("Security group ID", { exact: true }).fill("sg-12345678");
  await page.getByLabelText("Existing EC2 key pair name", { exact: true }).fill("dev-key");
  await page.getByLabelText("Expiry (hours)", { exact: true }).fill("25");
  await button("Review launch").click();
  expect(client.create).not.toHaveBeenCalled();
  await page.getByLabelText("Expiry (hours)", { exact: true }).fill("2");
  await button("Review launch").click();
  await expect.element(page.getByText("Cancelled.", { exact: true })).toBeVisible();
  expect(client.create).toHaveBeenCalledExactlyOnceWith({
    scope,
    worktree: local.id,
    checkout: "/work/docs-a",
    imageId: "ami-12345678",
    instanceType: "t3.micro",
    subnetId: "subnet-12345678",
    securityGroupId: "sg-12345678",
    keyName: "dev-key",
    ttlHours: 2,
  });
  await button("Checkout").click();
  await page.getByRole("option", { name: /task\/beta/u }).click();
  await button("Review launch").click();
  await expect.element(page.getByRole("alert")).toHaveTextContent("EC2 receipt unavailable");
  await button("Review launch").click();
  await expect.element(page.getByText(machine.instanceId, { exact: true })).toBeVisible();
  expect(client.create.mock.calls.map(([ask]) => ask.checkout)).toEqual([
    "/work/docs-a",
    "/work/docs-b",
    "/work/docs-b",
  ]);
  expect(client.create.mock.calls[2]).toEqual(client.create.mock.calls[1]);
  await expect.element(page.getByText("Worktree /work/docs-b", { exact: true })).toBeVisible();
  expect(client.ssh).not.toHaveBeenCalled();
  expect(client.terminate).not.toHaveBeenCalled();
});

it("keeps successful scope results alongside scan failures and uses the selected instance receipt", async () => {
  const other = { ...scope, region: "us-west-2" };
  const target = { ...machine, scope: other, clientToken: "other-receipt" };
  const denied = { ...scope, account: "111111111111" };
  const client = fixture();
  let terminating = false;
  client.scopes.mockResolvedValue([scope, denied, other]);
  client.list.mockImplementation(async (checked) => {
    if (checked.account === denied.account) throw new Error("Account unavailable");
    return {
      machines: checked.region === scope.region ? [machine] : terminating ? [] : [target],
      incomplete: checked.region !== scope.region,
    };
  });
  client.terminate.mockRejectedValueOnce(cancelled).mockImplementation(async () => {
    terminating = true;
  });
  const notify = await show(client);
  expect(notify).toHaveBeenCalledExactlyOnceWith(
    "2 tagged EC2 instances found. Some AWS inventory checks failed. Open Worktree machines in the Hosts menu to review.",
  );
  await expect
    .element(page.getByRole("alert").filter({ hasText: "Account unavailable" }))
    .toHaveTextContent("111111111111 · us-east-1 · fixture: Account unavailable");
  const second = page.getByRole("listitem").filter({ hasText: "us-west-2" });
  const warning = page.getByRole("alert").filter({ hasText: "Incomplete EC2 inventory" });
  await expect.element(warning).toBeVisible();
  expect(warning.element().textContent).toContain("us-west-2");
  await second.getByRole("button", { name: "Review termination" }).click();
  await expect.element(page.getByText("Cancelled.", { exact: true })).toBeVisible();
  expect(client.terminate).toHaveBeenCalledExactlyOnceWith(target);
  await expect.element(second).toBeVisible();
  await second.getByRole("button", { name: "Review termination" }).click();
  await expect
    .element(page.getByText(`EC2 accepted termination for ${machine.instanceId}.`))
    .toBeVisible();
  await expect.element(second).not.toBeInTheDocument();
  await expect.element(page.getByRole("listitem").filter({ hasText: "us-east-1" })).toBeVisible();
});

it("counts one instance across AWS profile aliases and cleans up with its successful scope", async () => {
  const alias = { ...scope, profile: "alias" };
  const client = fixture();
  const verified = { ...machine, worktree: "checkout-tag", checkout: "/work/docs-b" };
  client.scopes.mockResolvedValue([scope, alias]);
  client.list.mockImplementation(async (listed) => ({
    machines: [
      listed.profile === scope.profile
        ? { ...verified, projectId: null, checkout: null }
        : { ...verified, scope: listed, address: "192.0.2.6" },
    ],
    incomplete: false,
  }));
  client.terminate.mockRejectedValueOnce(cancelled);
  const notify = await show(client);
  expect(notify).toHaveBeenCalledExactlyOnceWith(
    "1 tagged EC2 instance found. Open Worktree machines in the Hosts menu to review.",
  );
  expect(page.getByRole("listitem").elements()).toHaveLength(1);
  const row = page.getByRole("listitem");
  await expect.element(row.getByText("Worktree /work/docs-b", { exact: true })).toBeVisible();
  await expect.element(row.getByText("192.0.2.5", { exact: true })).toBeVisible();
  await button("Prepare pinned SSH").click();
  expect(client.ssh).toHaveBeenCalledExactlyOnceWith(verified);
  await button("Review termination").click();
  expect(client.terminate).toHaveBeenCalledExactlyOnceWith(verified);
  await expect.element(page.getByText("Cancelled.", { exact: true })).toBeVisible();
});

it.each([
  { clientToken: "other-launch" },
  { worktree: "other-worktree" },
  { expiresAt: machine.expiresAt + 1 },
])(
  "keeps checkout labels separate when an alias reports a different receipt (%j)",
  async (change) => {
    const client = fixture();
    const first = { ...machine, projectId: null, checkout: null };
    client.scopes.mockResolvedValue([scope, { ...scope, profile: "alias" }]);
    client.list.mockImplementation(async (listed) => ({
      machines: [
        listed.profile === scope.profile
          ? first
          : { ...machine, ...change, scope: listed, checkout: "/work/docs-b" },
      ],
      incomplete: false,
    }));
    const store = new CloudMachinesStore(client);
    await store.refresh();
    expect(store.getSnapshot().machines).toEqual([first]);
  },
);

it("only displays a pinned SSH config after the selected instance's console check succeeds", async () => {
  const client = fixture();
  client.list.mockResolvedValue({ machines: [machine], incomplete: false });
  client.ssh.mockRejectedValueOnce(new Error("Console key not ready"));
  await show(client);
  expect(client.ssh).not.toHaveBeenCalled();
  await button("Prepare pinned SSH").click();
  await expect.element(page.getByRole("alert")).toHaveTextContent("Console key not ready");
  expect(page.getByText(pin.configPath).elements()).toHaveLength(0);
  await button("Prepare pinned SSH").click();
  expect(client.ssh).toHaveBeenCalledWith(machine);
  await expect.element(page.getByText(pin.configPath)).toBeVisible();
  await expect.element(page.getByText(pin.hostKey)).toBeVisible();
  client.list.mockResolvedValue({
    machines: [{ ...machine, clientToken: "replacement", address: null }],
    incomplete: false,
  });
  await button("Refresh inventory").click();
  await expect.element(page.getByText(pin.configPath)).not.toBeInTheDocument();
  await expect.element(button("Prepare pinned SSH")).toHaveAttribute("aria-disabled", "true");
});

it("forgets only a verified-empty saved scope and shows a refusal without dropping it", async () => {
  const empty = { ...scope, region: "eu-west-1" };
  const incomplete = { ...scope, region: "us-east-2" };
  const client = fixture();
  let forgotten = false;
  client.scopes.mockImplementation(async () =>
    forgotten ? [scope, incomplete] : [scope, empty, incomplete],
  );
  client.list.mockImplementation(async (listed) => ({
    machines: listed.region === scope.region ? [machine] : [],
    incomplete: listed.region === incomplete.region,
  }));
  client.forget
    .mockRejectedValueOnce(new Error("An unresolved reservation remains"))
    .mockImplementation(async () => {
      forgotten = true;
    });
  await show(client);
  await page.getByText("Saved AWS scopes with no tagged instances").click();
  const actions = page.getByRole("button", { name: /^Forget /u });
  expect(actions.elements()).toHaveLength(1);
  const forget = button("Forget 012345678901 · eu-west-1 · fixture");
  await forget.click();
  await expect.element(page.getByText("An unresolved reservation remains")).toBeVisible();
  await expect.element(forget).toBeVisible();
  await forget.click();
  await expect.element(forget).not.toBeInTheDocument();
  await expect.element(page.getByText(machine.instanceId, { exact: true })).toBeVisible();
  expect(client.forget.mock.calls).toEqual([[empty], [empty]]);
});

it("finds tagged instances in a user-specified scope with no saved scope", async () => {
  const client = fixture();
  client.scopes.mockResolvedValue([]);
  client.list.mockResolvedValue({ machines: [machine], incomplete: false });
  await show(client);
  expect(client.list).not.toHaveBeenCalled();
  await page.getByText("Check another AWS account or region").click();
  await page.getByLabelText("AWS CLI profile").fill(scope.profile);
  await page.getByLabelText("AWS account ID").fill(scope.account);
  await page.getByLabelText("AWS region").fill(scope.region);
  await button("Find tagged instances").click();
  expect(client.list).toHaveBeenCalledExactlyOnceWith(scope);
  await expect.element(page.getByText(machine.instanceId, { exact: true })).toBeVisible();
  expect(client.create).not.toHaveBeenCalled();
  expect(client.terminate).not.toHaveBeenCalled();
});

it("sends a managed launch only after the user chooses a checkout and reviews the operator disclosure", async () => {
  const cli = fixture();
  const lease: ManagedLease = {
    leaseId: "lease-one",
    checkoutId: "checkout-two",
    expiresAt: 2_100_000_000,
    status: "active",
  };
  const settings = vi
    .spyOn(managedMachines, "settings")
    .mockResolvedValue({ endpoint: "https://managed.example.test" });
  const inventory = vi.spyOn(managedMachines, "list").mockResolvedValue([]);
  const create = vi
    .spyOn(managedMachines, "create")
    .mockRejectedValueOnce({ code: "cancelled", message: "Cancelled" })
    .mockResolvedValue(lease);
  const ssh = vi.spyOn(managedMachines, "ssh").mockResolvedValue({
    address: "192.0.2.7",
    configPath: "/fixture/pinned",
    hostKey: "ssh-ed25519 fixture",
  });
  const remove = vi.spyOn(managedMachines, "remove").mockResolvedValue(undefined);
  try {
    await show(cli);
    expect(settings).not.toHaveBeenCalled();
    await button("Provisioning").click();
    await page.getByRole("option", { name: "Managed service", exact: true }).click();
    await expect.element(page.getByText(/your code runs on the operator/i)).toBeVisible();
    await expect
      .element(page.getByText("https://managed.example.test", { exact: true }))
      .toBeVisible();
    expect(create).not.toHaveBeenCalled();
    await button("Managed project").click();
    expect(page.getByRole("option", { name: /Remote/u }).elements()).toHaveLength(0);
    await page.getByRole("option", { name: /Docs/u }).click();
    await button("Managed checkout").click();
    await page.getByRole("option", { name: /task\/beta/u }).click();
    const ttl = page.getByLabelText("Managed expiry (hours)", { exact: true });
    await ttl.fill("25");
    await button("Review managed launch").click();
    expect(create).not.toHaveBeenCalled();
    await ttl.fill("2");
    await button("Review managed launch").click();
    await expect.element(page.getByText("Cancelled.", { exact: true })).toBeVisible();
    expect(create).toHaveBeenCalledExactlyOnceWith(
      {
        projectId: local.id,
        checkout: "/work/docs-b",
        ttlHours: 2,
      },
      "https://managed.example.test",
    );
    expect(ssh).not.toHaveBeenCalled();
    expect(remove).not.toHaveBeenCalled();
    await button("Review managed launch").click();
    await expect.element(page.getByText("Managed lease lease-one is active.")).toBeVisible();
    await button("Verify SSH host key").click();
    await expect.element(page.getByText("ssh-ed25519 fixture")).toBeVisible();
    expect(ssh).toHaveBeenCalledExactlyOnceWith(
      lease.leaseId,
      lease.checkoutId,
      "https://managed.example.test",
    );
    await button("Review lease cleanup").click();
    await expect.element(page.getByText("Cleanup requested for lease-one.")).toBeVisible();
    expect(remove).toHaveBeenCalledExactlyOnceWith(
      lease.leaseId,
      lease.checkoutId,
      "https://managed.example.test",
    );
    await expect.poll(() => inventory.mock.calls.length).toBe(2);
    expect(cli.create).not.toHaveBeenCalled();
  } finally {
    vi.restoreAllMocks();
  }
});

it("keeps managed provisioning unavailable until the desktop has a configured endpoint", async () => {
  vi.spyOn(managedMachines, "settings").mockResolvedValue({ endpoint: null });
  const inventory = vi.spyOn(managedMachines, "list");
  const create = vi.spyOn(managedMachines, "create");
  try {
    await show(fixture());
    await button("Provisioning").click();
    await page.getByRole("option", { name: "Managed service", exact: true }).click();
    await expect
      .element(page.getByText("Configure a managed service endpoint to launch a machine."))
      .toBeVisible();
    expect(inventory).not.toHaveBeenCalled();
    expect(create).not.toHaveBeenCalled();
    expect(button("Review managed launch").elements()).toHaveLength(0);
    await button("Provisioning").click();
    await page.getByRole("option", { name: "My cloud CLI", exact: true }).click();
    await expect.element(button("New EC2 machine")).toBeVisible();
  } finally {
    vi.restoreAllMocks();
  }
});

it("keeps healthy managed lease cleanup available when a sibling cannot be verified", async () => {
  const healthy: ManagedLease = {
    leaseId: "healthy",
    checkoutId: "first",
    expiresAt: 2_100_000_000,
    status: "active",
  };
  const sibling: ManagedLease = { ...healthy, leaseId: "unverified", checkoutId: "second" };
  const unavailable: ManagedLease = { ...sibling, status: "unverified" };
  vi.spyOn(managedMachines, "settings").mockResolvedValue({
    endpoint: "https://managed.example.test",
  });
  vi.spyOn(managedMachines, "list")
    .mockResolvedValueOnce([healthy, sibling])
    .mockResolvedValueOnce([healthy, unavailable])
    .mockResolvedValue([unavailable]);
  const remove = vi.spyOn(managedMachines, "remove").mockResolvedValue(undefined);
  try {
    await show(fixture());
    await button("Provisioning").click();
    await page.getByRole("option", { name: "Managed service", exact: true }).click();
    const other = page.getByRole("group", { name: "Lease unverified", exact: true });
    const ssh = other.getByRole("button", { name: "Verify SSH host key" });
    await expect.element(ssh).toBeEnabled();
    await button("Refresh managed machines").click();
    await expect.element(ssh).toBeDisabled();
    const selected = page.getByRole("group", { name: "Lease healthy", exact: true });
    await selected.getByRole("button", { name: "Review lease cleanup" }).click();
    await expect.element(selected).not.toBeInTheDocument();
    await expect.element(ssh).toBeDisabled();
    expect(remove).toHaveBeenCalledExactlyOnceWith(
      healthy.leaseId,
      healthy.checkoutId,
      "https://managed.example.test",
    );
  } finally {
    vi.restoreAllMocks();
  }
});
