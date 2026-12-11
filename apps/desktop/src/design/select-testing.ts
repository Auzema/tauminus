// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Browser-test helpers for dropdowns. They drive a native <select> and the
// app-drawn `Select` alike, as a user would: open it, then pick the option.

import { expect, vi } from "vitest";
import { type Locator, userEvent } from "vitest/browser";

interface Scope {
  getByRole: Locator["getByRole"];
}

/** A dropdown by its accessible name: a native select, or a Select's trigger. */
export function picker(scope: Scope, name: string, exact = false): Locator {
  return scope
    .getByRole("combobox", { name, exact })
    .or(scope.getByRole("button", { name, exact: true }));
}

const optionOf = (value: string) =>
  document.querySelector<HTMLElement>(
    `[role="listbox"] [role="option"][data-value="${CSS.escape(value)}"]`,
  );

/** Waits for the dropdown to render, as a locator action would, then returns it. */
async function present(target: Locator): Promise<Element> {
  return vi.waitUntil(() => target.query() ?? false);
}

/** Picks the option whose value is `value`. */
export async function choose(target: Locator, value: string): Promise<void> {
  const element = await present(target);
  if (element instanceof HTMLSelectElement) {
    await target.selectOptions(value);
    return;
  }
  await target.click();
  const option = await vi.waitUntil(() => optionOf(value) ?? false);
  await userEvent.click(option);
}

/** The value a dropdown shows. */
export function pickedValue(target: Locator): string {
  const element = target.element();
  if (element instanceof HTMLSelectElement) return element.value;
  return element.getAttribute("data-value") ?? "";
}

/** Waits until the dropdown shows `value`. */
export async function expectPicked(target: Locator, value: string): Promise<void> {
  await present(target);
  await vi.waitFor(() => expect(pickedValue(target)).toBe(value));
}

/** The values a dropdown offers, in order; a Select is opened and closed again. */
export async function optionValues(target: Locator): Promise<string[]> {
  const element = await present(target);
  if (element instanceof HTMLSelectElement)
    return [...element.querySelectorAll("option")].map((option) => option.value);
  await target.click();
  await vi.waitUntil(() => document.querySelector('[role="listbox"]'));
  const values = [...document.querySelectorAll('[role="listbox"] [role="option"]')].map(
    (option) => option.getAttribute("data-value") ?? "",
  );
  await userEvent.keyboard("{Escape}");
  return values;
}
