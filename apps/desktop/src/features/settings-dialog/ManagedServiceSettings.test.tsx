// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { managedServiceSettings } from "@/ipc/managed-machines.ts";
import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { SettingsDialog } from "./SettingsDialog.tsx";

const open = () =>
  render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={[]}
      group="connections"
      onClose={() => undefined}
    />,
  );

afterEach(() => vi.restoreAllMocks());

it("repairs an invalid selection, switches operators, and clears the saved endpoint", async () => {
  const writes: (string | null)[] = [];
  let endpoint: string | null | undefined;
  vi.spyOn(managedServiceSettings, "read").mockImplementation(async () => {
    if (endpoint === undefined) throw new Error("private fixture");
    return { endpoint };
  });
  vi.spyOn(managedServiceSettings, "save").mockImplementation(async (selection) => {
    if (selection !== null && !selection.startsWith("https://")) throw new Error("invalid URL");
    endpoint = selection;
    writes.push(endpoint);
    return { endpoint };
  });
  const screen = await open();
  const field = screen.getByRole("textbox", { name: "Managed VM service endpoint" });
  const save = screen.getByRole("button", { name: "Save endpoint" });
  await expect.element(screen.getByText(/configured endpoint could not be read/)).toBeVisible();
  await field.fill("bad-url");
  await save.click();
  await expect.element(screen.getByText(/Could not save the endpoint/)).toBeVisible();
  expect(writes).toEqual([]);
  const first = "https://hosted.example.test";
  const second = "https://self.example.test/base";
  await field.fill(first);
  await save.click();
  await expect.element(screen.getByText("Managed VM endpoint saved.")).toBeVisible();
  await field.fill(second);
  await save.click();
  await expect.poll(() => writes).toEqual([first, second]);
  await screen.unmount();
  const reopened = await open();
  const persisted = reopened.getByRole("textbox", { name: "Managed VM service endpoint" });
  await expect.element(persisted).toHaveValue(second);
  await persisted.fill("");
  const help =
    "Enter the base URL of your hosted or self-hosted operator. Clear this field and save to " +
    "prevent new managed VM launches. At startup, Tauminus can still contact previously used " +
    "operators to check for outstanding leases.";
  await expect.element(reopened.getByText(help, { exact: true })).toBeVisible();
  await expect.element(persisted).toHaveAccessibleDescription(help);
  await reopened.getByRole("button", { name: "Save endpoint" }).click();
  await expect.element(reopened.getByText("Managed VM endpoint cleared.")).toBeVisible();
  expect(writes).toEqual([first, second, null]);
});
