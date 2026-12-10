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
    if ("project" in checked) throw new Error("Unexpected Google scope");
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
    "2 tagged cloud instances found. Some cloud inventory checks failed. Open Worktree machines in the Hosts menu to review.",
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
  client.scopes.mockResolvedValue([scope, alias]);
  client.list.mockImplementation(async (listed) => ({
    machines: [{ ...machine, scope: listed }],
    incomplete: false,
  }));
  client.terminate.mockRejectedValueOnce(cancelled);
  const notify = await show(client);
  expect(notify).toHaveBeenCalledExactlyOnceWith(
    "1 tagged cloud instance found. Open Worktree machines in the Hosts menu to review.",
  );
  expect(page.getByRole("listitem").elements()).toHaveLength(1);
  await button("Review termination").click();
  expect(client.terminate).toHaveBeenCalledExactlyOnceWith(machine);
  await expect.element(page.getByText("Cancelled.", { exact: true })).toBeVisible();
});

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
    machines: "region" in listed && listed.region === scope.region ? [machine] : [],
    incomplete: "region" in listed && listed.region === incomplete.region,
  }));
  client.forget
    .mockRejectedValueOnce(new Error("An unresolved reservation remains"))
    .mockImplementation(async () => {
      forgotten = true;
    });
  await show(client);
  await page.getByText("Saved cloud scopes with no tagged instances").click();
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

it("reviews a Google VM for a registered checkout and uses its receipt for SSH and cleanup", async () => {
  const client = fixture();
  const google = { project: "example-project", zone: "us-central1-a" };
  const target = {
    ...machine,
    scope: google,
    instanceId: "12345",
    originalInstanceId: "12345",
    checkout: "/work/docs-b",
  };
  client.scopes.mockResolvedValue([google]);
  client.list.mockResolvedValue({ machines: [target], incomplete: false });
  client.create.mockResolvedValue(target);
  const notify = await show(client);
  expect(notify).toHaveBeenCalledOnce();
  expect(client.list).toHaveBeenCalledWith(google);
  await button("New Google Cloud machine").click();
  await expect
    .element(page.getByText(/Stopping or suspending it early clears the termination time/u))
    .toBeVisible();
  await expect
    .element(page.getByText(/Disk charges continue until the disks are deleted/u))
    .toBeVisible();
  await expect
    .element(page.getByText(/manually clean up any remaining VM and disks/u))
    .toBeVisible();
  await button("Local project").click();
  await page.getByRole("option", { name: /Docs/u }).click();
  await button("Checkout").click();
  await page.getByRole("option", { name: /task\/beta/u }).click();
  await page
    .getByLabelText("Google Cloud project ID", { exact: true })
    .first()
    .fill(google.project);
  await page.getByLabelText("Compute Engine zone", { exact: true }).first().fill(google.zone);
  await page.getByLabelText("Machine type", { exact: true }).fill("e2-micro");
  await page.getByLabelText("Subnet", { exact: true }).fill("default");
  await button("Review launch").click();
  expect(client.create).toHaveBeenCalledExactlyOnceWith({
    scope: google,
    worktree: local.id,
    checkout: "/work/docs-b",
    machineType: "e2-micro",
    subnet: "default",
    ttlHours: 1,
  });
  await button("Prepare pinned SSH").click();
  expect(client.ssh).toHaveBeenCalledWith(target);
  await expect
    .element(page.getByText("SSH host key pinned from the Google Cloud console."))
    .toBeVisible();
  await page.getByText("Manual cleanup in Compute Engine").click();
  await expect.element(page.getByText(google.project, { exact: true })).toBeVisible();
  await expect.element(page.getByText(google.zone, { exact: true })).toBeVisible();
  await expect
    .element(page.getByText("tauminus-" + target.clientToken, { exact: true }))
    .toBeVisible();
  await expect.element(page.getByText(target.instanceId, { exact: true }).last()).toBeVisible();
  expect(button("Review termination").query()).toBeNull();
  expect(client.terminate).not.toHaveBeenCalled();
});

it("keeps a Google VM with changed terms visible for manual cleanup and prevents SSH", async () => {
  const client = fixture();
  const google = { project: "example-project", zone: "us-central1-a" };
  const reason = "The name now identifies a different VM. Review both IDs in Compute Engine.";
  const changed = {
    ...machine,
    scope: google,
    instanceId: "54321",
    originalInstanceId: "12345",
    cleanupReason: reason,
  };
  client.scopes.mockResolvedValue([google]);
  client.list.mockResolvedValue({ machines: [changed], incomplete: false });
  await show(client);
  await expect.element(page.getByText(reason)).toBeVisible();
  await expect.element(button("Prepare pinned SSH")).toHaveAttribute("aria-disabled", "true");
  await page.getByText("Manual cleanup in Compute Engine").click();
  await expect.element(page.getByText(changed.originalInstanceId, { exact: true })).toBeVisible();
  await expect
    .element(page.getByText(/If the IDs differ, leave the current VM in place/u))
    .toBeVisible();
  expect(button("Review termination").query()).toBeNull();
  expect(client.ssh).not.toHaveBeenCalled();
  expect(client.terminate).not.toHaveBeenCalled();
});

it("asks for original launch records when this device only has the inventory ID", async () => {
  const client = fixture();
  const google = { project: "example-project", zone: "us-central1-a" };
  client.scopes.mockResolvedValue([google]);
  client.list.mockResolvedValue({
    machines: [{ ...machine, scope: google, instanceId: "54321" }],
    incomplete: false,
  });
  await show(client);
  await page.getByText("Manual cleanup in Compute Engine").click();
  await expect.element(page.getByText(/no recorded original instance ID/u)).toBeVisible();
  await expect.element(page.getByText(/against the original launch records/u)).toBeVisible();
  expect(client.terminate).not.toHaveBeenCalled();
});
