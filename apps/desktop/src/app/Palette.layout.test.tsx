// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, expect, it } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { Workbench } from "@/app/workbench.ts";

import { Palette } from "./Palette.tsx";

const shells: Workbench[] = [];
afterEach(() => {
  for (const shell of shells.splice(0)) shell.dispose();
});

it("fits its results, so no match leaves no empty sheet", async () => {
  await page.viewport(1200, 760);
  const app = new Workbench({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(app);
  app.setPaletteOpen(true);
  const view = await render(<Palette shell={app} />);
  const dialog = () =>
    view.getByRole("dialog", { name: "Command palette" }).element().getBoundingClientRect();
  await expect.element(view.getByRole("option").first()).toBeVisible();
  const full = dialog().height;

  await userEvent.type(view.getByRole("combobox", { name: "Search commands" }), "zzqqxx");
  await expect.element(view.getByText(/No command or project matches/u)).toBeVisible();
  // The field and the message, not the 520 px sheet the commands fill.
  expect(dialog().height).toBeLessThan(200);
  expect(dialog().height).toBeLessThan(full);
});
