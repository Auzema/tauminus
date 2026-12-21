// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { managedServiceSettings } from "@/ipc/managed-machines.ts";
import { afterEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { SettingsDialog } from "./SettingsDialog.tsx";

async function open() {
  const screen = await render(
    <SettingsDialog
      client={fakeSettings()}
      hosts={[]}
      group="connections"
      onClose={() => undefined}
    />,
  );
  await screen.getByText("Managed VMs", { exact: true }).click();
  return screen;
}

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
  const save = screen.getByRole("button", { name: "Save", exact: true });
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
  // One line, as every setting row, and who is still contacted on a line of its own.
  const help = "Operator URL for managed VMs. Empty stops new launches.";
  await expect.element(reopened.getByText(help, { exact: true })).toBeVisible();
  await expect
    .element(reopened.getByText(/still asked about open leases at startup/u))
    .toBeVisible();
  await expect.element(persisted).toHaveAccessibleDescription(help);
  await reopened.getByRole("button", { name: "Save", exact: true }).click();
  await expect.element(reopened.getByText("Managed VM endpoint cleared.")).toBeVisible();
  expect(writes).toEqual([first, second, null]);
});
