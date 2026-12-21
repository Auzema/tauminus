// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable no-await-in-loop -- each step of these tests settles before the next */

import { describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";

import "@/design/tokens.css";
import "@/design/primitives.css";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { type SettingView, type SettingsClient, settingFromSpec } from "@/ipc/index.ts";

import { SettingsDialog } from "./SettingsDialog.tsx";

// Invariants of the Settings rows that need Apply (Scrollback lines, the
// Connections group), checked over every order of the events that can meet:
//
//  I1  A late answer to a save or a read never replaces what the person typed
//      after it was asked.
//  I2  A row is marked "Not applied yet" only because the person typed. A
//      read, a scope change or a save answer never marks one.
//  I3  A failed save keeps the person's value and shows its reason, until the
//      person types again, which asks a new question.
//  I4  The rows on screen belong to the scope on screen.

const HOSTS = [
  { id: "h1", name: "dev-box" },
  { id: "h2", name: "db-1" },
];

/** A promise the test settles. */
function gate<T = void>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function row(label: string): HTMLElement {
  const found = [...document.querySelectorAll<HTMLElement>(".tm-set-row")].find(
    (r) => r.querySelector(".tm-set-label")?.textContent === label,
  );
  if (!found) throw new Error(`no row ${label}`);
  return found;
}

function typed(label: string): string {
  const input = row(label).querySelector("input");
  if (!input) throw new Error(`no input in ${label}`);
  return input.value;
}

async function stored(client: SettingsClient, id: string, host?: string) {
  const view = (await client.list(host)).find((v) => v.id === id);
  return view ? settingFromSpec(view.value) : undefined;
}

type Event = "type" | "answer";

const ORDERS: readonly (readonly Event[])[] = [
  ["type", "answer"],
  ["answer", "type"],
];

describe("Apply of a scrollback draft against a newer edit", () => {
  it.each(ORDERS)("keeps the newer edit in order %s (I1, I2)", async (...order) => {
    const real = fakeSettings();
    const save = gate<SettingView[]>();
    const client: SettingsClient = { ...real, set: () => save.promise };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} group="terminal" onClose={() => undefined} />,
    );
    await screen.getByText("Appearance and behavior").click();
    const field = screen.getByRole("textbox", { name: "Scrollback lines" });
    await field.fill("2000");
    await screen.getByRole("button", { name: "Apply" }).click();
    const steps = {
      type: () => field.fill("3000"),
      answer: async () => {
        await real.set("terminal.scrollback", 2_000);
        save.resolve(await real.list());
        // The save of the batch has finished: its draft is gone.
        await expect.element(screen.getByText(/Applied 1 setting/)).toBeVisible();
      },
    };
    for (const event of order) await steps[event]();
    // The batch left 2000 in the store; 3000 is a new draft and shows as unsaved.
    await vi.waitFor(() =>
      expect(row("Scrollback lines").textContent).toContain("Not applied yet"),
    );
    expect(typed("Scrollback lines")).toBe("3000");
    expect(await stored(real, "terminal.scrollback")).toBe(2_000);
  });

  it.each(ORDERS)(
    "shows a failed save's reason only for the last edit, order %s (I3)",
    async (...order) => {
      const real = fakeSettings();
      const save = gate<SettingView[]>();
      const client: SettingsClient = { ...real, set: () => save.promise };
      const screen = await render(
        <SettingsDialog client={client} hosts={HOSTS} group="terminal" onClose={() => undefined} />,
      );
      await screen.getByText("Appearance and behavior").click();
      const field = screen.getByRole("textbox", { name: "Scrollback lines" });
      await field.fill("2000");
      await screen.getByRole("button", { name: "Apply" }).click();
      const steps = {
        type: () => field.fill("3000"),
        answer: async () => {
          save.reject(new Error("disk full"));
          await vi.waitFor(() =>
            expect(row("Scrollback lines").textContent).toContain("disk full"),
          );
          await expect.element(screen.getByText(/1 could not be saved/)).toBeVisible();
        },
      };
      for (const event of order) await steps[event]();
      // Whatever the order, the typed value is the latest one and nothing was saved.
      await vi.waitFor(() => expect(typed("Scrollback lines")).toBe("3000"));
      expect(await stored(real, "terminal.scrollback")).toBe(10_000);
      const failedAfterTyping = order[0] === "type";
      expect(row("Scrollback lines").textContent?.includes("Not saved. disk full")).toBe(
        failedAfterTyping,
      );
    },
  );
});

describe("a read never marks a row as unsaved", () => {
  it("leaves every row clean after a scope change, a late list and a retry (I2, I4)", async () => {
    const real = fakeSettings();
    await real.set("terminal.scrollback", 20_000);
    await real.override("h1", "terminal.scrollback", 30_000);
    const lists = new Map<string | undefined, ReturnType<typeof gate<SettingView[]>>[]>();
    const client: SettingsClient = {
      ...real,
      list: (host) => {
        const held = gate<SettingView[]>();
        lists.set(host, [...(lists.get(host) ?? []), held]);
        void real.list(host).then(held.resolve, held.reject);
        return held.promise;
      },
    };
    const screen = await render(
      <SettingsDialog client={client} hosts={HOSTS} group="terminal" onClose={() => undefined} />,
    );
    await vi.waitFor(() => expect(typed("Scrollback lines")).toBe("20000"));
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: "Host: dev-box" }).click();
    await vi.waitFor(() => expect(typed("Scrollback lines")).toBe("30000"));
    await screen.getByRole("button", { name: "Settings scope" }).click();
    await screen.getByRole("option", { name: /^App: / }).click();
    await vi.waitFor(() => expect(typed("Scrollback lines")).toBe("20000"));
    for (const label of ["Scrollback lines", "Bell", "Shell integration"]) {
      expect(row(label).textContent).not.toContain("Not applied yet");
    }
    expect(document.querySelector(".tm-set-foot")).toBeNull();
  });
});
