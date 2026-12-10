// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import "@/app/styles.css";
import { expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import type { AzureClient } from "@/ipc/azure-machines.ts";
import { AzureMachinesPanel } from "./AzureMachinesPanel.tsx";

it("sends the selected sibling checkout and subscription for native approval", async () => {
  const client = {
    scopes: vi.fn<AzureClient["scopes"]>().mockResolvedValue([]),
    list: vi.fn<AzureClient["list"]>(),
    create: vi
      .fn<AzureClient["create"]>()
      .mockRejectedValue(new Error("Cancelled in native dialog")),
    ssh: vi.fn<AzureClient["ssh"]>(),
    cleanupPage: vi.fn<AzureClient["cleanupPage"]>(),
  };
  const busy = vi.fn<(state: boolean) => void>();
  await render(
    <AzureMachinesPanel
      client={client}
      onBusy={busy}
      projects={[
        {
          id: "docs",
          name: "Docs",
          path: "/work/docs",
          host: null,
          home: false,
          hostKnown: true,
          order: 0,
          origin: { kind: "manual" },
        },
      ]}
      listCheckouts={async () => [
        { branch: "task/alpha", path: "/work/docs-alpha" },
        { branch: "task/beta", path: "/work/docs-beta" },
      ]}
    />,
  );
  await page.getByLabelText("Azure subscription ID").fill("fixture-subscription");
  await page.getByLabelText("Resource group").fill("fixture-group");
  await page.getByLabelText("DevTest Lab", { exact: true }).fill("devlab");
  await page.getByText("Create an Azure VM", { exact: true }).click();
  await page.getByLabelText("Local project", { exact: true }).click();
  await page.getByRole("option", { name: "Docs", exact: true }).click();
  await page.getByLabelText("Checkout", { exact: true }).click();
  await page.getByRole("option", { name: "/work/docs-beta", exact: true }).click();
  for (const [label, value] of [
    ["Linux image (publisher:offer:sku:version)", "Canonical:ubuntu:server:latest"],
    ["VM size", "Standard_B2s"],
    ["Lab virtual network", "labnet"],
    ["Lab subnet", "workers"],
    ["Linux login", "worker"],
    ["Ed25519 login public key", "fixture-public-key"],
  ] as const) {
    // oxlint-disable-next-line no-await-in-loop -- enter each launch field before submitting the form
    await page.getByLabelText(label, { exact: true }).fill(value);
  }
  await page.getByRole("button", { name: "Review Azure launch" }).click();
  await expect.element(page.getByText("Cancelled in native dialog")).toBeVisible();
  expect(client.create).toHaveBeenCalledExactlyOnceWith({
    scope: { subscription: "fixture-subscription", group: "fixture-group", lab: "devlab" },
    project: "docs",
    checkout: "/work/docs-beta",
    size: "Standard_B2s",
    image: "Canonical:ubuntu:server:latest",
    network: "labnet",
    subnet: "workers",
    login: "worker",
    publicKey: "fixture-public-key",
    ttlHours: 1,
  });
  expect(busy.mock.calls).toEqual([[true], [false]]);
  expect(client.ssh).not.toHaveBeenCalled();
  expect(client.cleanupPage).not.toHaveBeenCalled();
});
